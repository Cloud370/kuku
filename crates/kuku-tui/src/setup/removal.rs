//! A review and its write are bound to the same local service and file bytes.
use super::config::Settings;
use crate::{
    i18n::ui,
    local_settings::{active_connection, ensure_same_service, wait_for_config},
    text::{single_line, single_line_path},
};
use kuku::config::{ModelRef, config_sha256};
use kuku_client::{Connection, ConnectionOptions, local::ServiceIdentity};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Scope {
    Model,
    Provider,
}

pub(crate) struct Plan {
    service: ServiceIdentity,
    settings: Settings,
    hash: String,
    pub(crate) scope: Scope,
    pub(crate) route: ModelRef,
}

// Configuration documents can contain inline credentials.
impl std::fmt::Debug for Plan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Plan")
            .field("scope", &self.scope)
            .finish_non_exhaustive()
    }
}

impl Plan {
    pub(crate) async fn prepare(
        options: ConnectionOptions,
        connection: Option<&Connection>,
        route: ModelRef,
        scope: Scope,
    ) -> Result<Box<Self>, String> {
        let active = active_connection(&options, connection).await?;
        let service = active.identity();
        let hash = active
            .status()
            .config_sha256
            .clone()
            .ok_or(ui().models_outdated())?;
        let default = active.status().config_default_model.clone();
        let path = service.config_path.clone();
        let settings = crate::i18n::blocking(move || {
            Settings::load_with_status(options, Some(path), &|name| std::env::var(name))
        })
        .await
        .map_err(|_| ui().models_outdated())?
        .map_err(|_| ui().models_outdated())?;
        if settings
            .original_bytes
            .as_deref()
            .map(config_sha256)
            .as_deref()
            != Some(hash.as_str())
            || settings.default_model() != default.as_ref()
            || !settings.registered(&route)
        {
            return Err(ui().models_outdated().into());
        }
        Ok(Box::new(Self {
            service,
            settings,
            hash,
            scope,
            route,
        }))
    }

    pub(crate) fn blocker(&self) -> Option<&'static str> {
        let t = ui();
        match self.scope {
            Scope::Provider if self.settings.is_default_provider(&self.route.connection) => {
                Some(t.models_protect_owner())
            }
            Scope::Model if self.settings.default_model() == Some(&self.route) => {
                Some(t.models_protect_default())
            }
            Scope::Model if !self.settings.exact_registration(&self.route) => {
                Some(t.models_uncertain())
            }
            _ => None,
        }
    }

    pub(crate) fn description(&self, current: Option<&ModelRef>) -> String {
        let t = ui();
        let provider = &self.route.connection;
        let mut rows = vec![t.models_owner(single_line(provider))];
        let mut registrations = Vec::new();
        match self.scope {
            Scope::Model => {
                rows.push(t.models_object(single_line(&self.route.model)));
                rows.push(String::new());
                rows.push(t.models_impact_one().into());
                rows.push(t.models_kept_one().into());
            }
            Scope::Provider => {
                registrations = self.settings.registration_keys(provider);
                rows.push(t.models_routes(registrations.len()));
                rows.push(String::new());
                rows.push(t.models_impact_all().into());
                rows.push(t.models_kept_all().into());
            }
        }
        if current.is_some_and(|route| {
            route == &self.route || self.scope == Scope::Provider && route.connection == *provider
        }) {
            rows.push(t.models_in_use().into());
        }
        rows.push(t.models_source(single_line_path(&self.settings.config_path)));
        if registrations.iter().any(|id| id.starts_with('$')) {
            rows.push(t.models_env_ids().into());
        }
        rows.extend(
            registrations
                .into_iter()
                .map(|model| format!("− {}", single_line(model))),
        );
        rows.join("\n")
    }

    pub(crate) async fn save(
        self,
        options: &ConnectionOptions,
        connection: Option<&Connection>,
    ) -> Result<(String, bool), String> {
        if let Some(reason) = self.blocker() {
            return Err(reason.into());
        }
        let active = active_connection(options, connection).await?;
        ensure_same_service(&self.service, &active.identity())?;
        if active.status().config_sha256.as_ref() != Some(&self.hash)
            || active.status().config_default_model.as_ref() != self.settings.default_model()
        {
            return Err(ui().models_outdated().into());
        }
        let name = match self.scope {
            Scope::Model => format!("{} / {}", self.route.connection, self.route.model),
            Scope::Provider => self.route.connection.clone(),
        };
        let saved = crate::i18n::blocking(move || match self.scope {
            Scope::Model => self.settings.remove_model(&self.route),
            Scope::Provider => self.settings.remove_provider(&self.route.connection),
        })
        .await
        .map_err(|_| ui().models_not_saved())??;
        Ok((
            name,
            wait_for_config(connection, &self.service, &saved).await,
        ))
    }
}
