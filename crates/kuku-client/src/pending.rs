use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{Acknowledgement, Action, Client, Command, Error, Target};

#[derive(Serialize, Deserialize)]
pub(crate) struct Submission<T> {
    pub(crate) channel: Option<String>,
    pub(crate) command: T,
}

impl<'a> Submission<&'a Command> {
    pub(crate) fn new(command: &'a Command, channel: Option<&str>) -> Self {
        let channel = match command.action {
            Action::Send { .. } | Action::ReplyQuestion { .. } | Action::ReplaceQueued { .. } => {
                channel.map(str::to_owned)
            }
            _ => None,
        };
        Self { channel, command }
    }
}

impl Submission<Command> {
    // Use the caller's immutable borrow after checking the entire saved intent.
    // An absent channel in an existing record is itself a recorded fact.
    fn checked(self, command: &Command) -> Result<Submission<&Command>, Error> {
        if self.command != *command {
            return Err(Error::PendingConflict(command.command_id.clone()));
        }
        Ok(Submission {
            channel: self.channel,
            command,
        })
    }
}

/// Filesystem-backed pending commands that survive closing the client.
#[derive(Debug, Clone)]
pub struct PendingStore {
    path: PathBuf,
    pub(crate) channel: Option<std::sync::Arc<str>>,
}

impl PendingStore {
    /// Open or create a private directory for pending command files.
    pub fn open(path: &Path) -> Result<Self, Error> {
        kuku::util::private_directory(path)?;
        Ok(Self {
            path: path.to_path_buf(),
            channel: None,
        })
    }

    /// Persist the command before starting its network request. Standalone stores
    /// record an unknown channel here. Retrying a saved command preserves its origin.
    pub fn save(&self, command: &Command) -> Result<(), Error> {
        self.persist(Submission::new(command, self.channel.as_deref()))
            .map(|_| ())
    }

    fn persist<'a>(
        &self,
        saved: Submission<&'a Command>,
    ) -> Result<Submission<&'a Command>, Error> {
        let _lock = self.lock()?;
        let command = saved.command;
        let path = self.command_path(&command.target, &command.command_id)?;
        if let Some(existing) = read(&path)? {
            return existing.checked(command);
        }
        let mut file = tempfile::NamedTempFile::new_in(&self.path)?;
        serde_json::to_writer(&mut file, &saved).map_err(io::Error::other)?;
        file.flush()?;
        file.as_file().sync_all()?;
        file.persist_noclobber(&path).map_err(|error| error.error)?;
        self.sync_directory()?;
        Ok(saved)
    }

    /// List the recoverable commands still held in this store.
    pub fn list(&self) -> Result<Vec<Command>, Error> {
        let _lock = self.lock()?;
        let mut commands = Vec::new();
        for entry in fs::read_dir(&self.path)? {
            let entry = entry?;
            if entry
                .path()
                .extension()
                .is_some_and(|extension| extension == "json")
            {
                if let Some(saved) = read(&entry.path())? {
                    commands.push(saved.command);
                }
            }
        }
        commands.sort_by(|left, right| {
            (
                &left.target.workspace,
                &left.target.session_id,
                &left.command_id,
            )
                .cmp(&(
                    &right.target.workspace,
                    &right.target.session_id,
                    &right.command_id,
                ))
        });
        Ok(commands)
    }

    /// Remove a confirmed or deliberately discarded command by its exact intent.
    pub fn remove(&self, command: &Command) -> Result<(), Error> {
        self.remove_checked(command, None)
    }

    fn remove_checked(
        &self,
        command: &Command,
        channel: Option<&Option<String>>,
    ) -> Result<(), Error> {
        let _lock = self.lock()?;
        let path = self.command_path(&command.target, &command.command_id)?;
        if let Some(existing) = read(&path)? {
            let saved = existing.checked(command)?;
            if channel.is_some_and(|expected| *expected != saved.channel) {
                return Err(Error::PendingConflict(command.command_id.clone()));
            }
            fs::remove_file(path)?;
            self.sync_directory()?;
        }
        Ok(())
    }

    /// Persist a new command with the client's channel, or retry the matching saved intent.
    /// A definitive outcome removes the record except for rejected queue edits.
    pub async fn submit(
        &self,
        client: &Client,
        command: &Command,
    ) -> Result<Acknowledgement, Error> {
        let saved = self.persist(Submission::new(command, client.channel.as_deref()))?;
        self.issue(client, saved).await
    }

    /// Submit a saved intent with its recorded channel. Missing and conflicting
    /// records fail before sending. Rejected queue edits remain recoverable.
    pub async fn submit_saved(
        &self,
        client: &Client,
        command: &Command,
    ) -> Result<Acknowledgement, Error> {
        let saved = self.load(command).await?.ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "pending command no longer exists")
        })?;
        self.issue(client, saved).await
    }

    async fn issue(
        &self,
        client: &Client,
        saved: Submission<&Command>,
    ) -> Result<Acknowledgement, Error> {
        let result = client.submit_inner(&saved, false).await;
        let definitive = match &result {
            Ok(_) => true,
            Err(error) => {
                error.definitively_rejected()
                    && !matches!(saved.command.action, Action::ReplaceQueued { .. })
            }
        };
        if definitive {
            self.remove_checked(saved.command, Some(&saved.channel))?;
        }
        result
    }

    /// Query and verify the receipt on reopening, keeping absent commands available for explicit retry.
    pub async fn reconcile(
        &self,
        client: &Client,
        command: &Command,
    ) -> Result<Option<Acknowledgement>, Error> {
        let Some(saved) = self.load(command).await? else {
            // An explicit CLI command ID can identify an already acknowledged command.
            return client
                .recover_inner(&Submission::new(command, client.channel.as_deref()))
                .await;
        };
        let result = client.recover_inner(&saved).await?;
        if result.is_some() {
            self.remove_checked(command, Some(&saved.channel))?;
        }
        Ok(result)
    }

    // Records are atomically published and never modified in place. Read just the
    // requested file off the async executor and release it before any HTTP call.
    pub(crate) async fn load<'a>(
        &self,
        command: &'a Command,
    ) -> Result<Option<Submission<&'a Command>>, Error> {
        let path = self.command_path(&command.target, &command.command_id)?;
        let saved = tokio::task::spawn_blocking(move || read(&path))
            .await
            .map_err(io::Error::other)??;
        saved.map(|record| record.checked(command)).transpose()
    }

    pub(crate) fn for_service(data_dir: &Path, scope: &str) -> Result<Self, Error> {
        fs::create_dir_all(data_dir)?;
        let root = data_dir.join("client-pending");
        kuku::util::private_directory(&root)?;
        Self::open(&root.join(format!("{:x}", Sha256::digest(scope.as_bytes()))))
    }

    fn command_path(&self, target: &Target, command_id: &str) -> Result<PathBuf, Error> {
        let identity = serde_json::to_vec(&(&target.workspace, &target.session_id, command_id))
            .map_err(io::Error::other)?;
        Ok(self
            .path
            .join(format!("{:x}.json", Sha256::digest(identity))))
    }

    fn lock(&self) -> io::Result<File> {
        let lock = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.path.join("lock"))?;
        lock.lock()?;
        Ok(lock)
    }

    fn sync_directory(&self) -> io::Result<()> {
        #[cfg(unix)]
        File::open(&self.path)?.sync_all()?;
        Ok(())
    }
}

fn read(path: &Path) -> Result<Option<Submission<Command>>, Error> {
    match File::open(path) {
        Ok(file) => serde_json::from_reader(io::BufReader::new(file))
            .map(Some)
            .map_err(|error| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("read pending command {}: {error}", path.display()),
                )
                .into()
            }),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}
