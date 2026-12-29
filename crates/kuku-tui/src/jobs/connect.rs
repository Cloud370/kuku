use std::path::PathBuf;
use std::time::Duration;

use kuku_client::local::LocalError;
use kuku_client::{Connection, Error};

use super::{Jobs, Message, Update, push};

const BUILD_RETRY_INTERVAL: Duration = Duration::from_secs(1);

async fn model_service(
    connection: &Connection,
    explicit_config: bool,
) -> Result<(String, Option<PathBuf>), Error> {
    let Some(local) = &connection.local else {
        return Ok((
            crate::config::remote_model_service(connection.client.endpoint()),
            None,
        ));
    };
    let config = if explicit_config {
        // connect_for_build already checked this resolved path against the service.
        local.config_path().to_owned()
    } else {
        // Without --config a running service can use a different file.
        let active = local
            .status()
            .await?
            .filter(|active| {
                crate::local_settings::same_service_endpoint(
                    connection.client.endpoint(),
                    active.endpoint(),
                )
            })
            .ok_or_else(|| Error::Options(crate::i18n::ui().service_changed().into()))?;
        active.identity().config_path
    };
    Ok((
        crate::config::local_model_service(local.data_dir(), &config),
        Some(config),
    ))
}

impl Jobs {
    pub(super) fn connect(&mut self) {
        Self::abort(&mut self.observer);
        Self::abort(&mut self.connector);
        let options = self.options.clone();
        let bound_service = self.model_service.clone();
        let build = self.build;
        let sender = self.sender.clone();
        self.connector = Some(self.tasks.spawn(crate::i18n::ui().run(async move {
            match crate::onboarding::required(&options).await {
                Ok(true) => {
                    push(&sender, Update::SetupRequired).await;
                    return;
                }
                Ok(false) => {}
                Err(error) => {
                    push(
                        &sender,
                        Update::ConnectFailed(Error::Options(error.to_string())),
                    )
                    .await;
                    return;
                }
            }
            let mut reported_wait = false;
            loop {
                let result = async {
                    let connection = match options.connect_for_build(build).await {
                        Err(Error::Local(LocalError::ConfigConflict { .. }))
                            if bound_service.is_some() =>
                        {
                            return Err(Error::Options(
                                crate::i18n::ui().service_config_switched().into(),
                            ));
                        }
                        result => result?,
                    };
                    let (service, config) =
                        model_service(&connection, options.config.is_some()).await?;
                    if let Some(bound) = &bound_service {
                        // Keep the same scope for open drafts and queued writes.
                        if bound != &service {
                            return Err(Error::Options(
                                crate::i18n::ui().service_config_switched().into(),
                            ));
                        }
                    } else {
                        let _ = sender.send(Message::ModelService(service, config)).await;
                    }
                    Ok(connection)
                }
                .await;
                let waiting =
                    matches!(&result, Err(Error::Local(LocalError::BuildDeferred { .. })));
                if (!waiting || !reported_wait)
                    && sender
                        .send(Message::Connection(Box::new(result)))
                        .await
                        .is_err()
                {
                    return;
                }
                if !waiting {
                    return;
                }
                reported_wait = true;
                tokio::time::sleep(BUILD_RETRY_INTERVAL).await;
            }
        })));
    }
}
