use crate::i18n::ui;
use std::time::Duration;

use kuku_client::local::{LocalConnection, ServiceIdentity};
use kuku_client::{Connection, ConnectionOptions};
use url::Url;

pub(crate) async fn active_service(
    options: &ConnectionOptions,
    connection: Option<&Connection>,
) -> Result<ServiceIdentity, String> {
    Ok(active_connection(options, connection).await?.identity())
}

pub(crate) async fn active_connection(
    options: &ConnectionOptions,
    connection: Option<&Connection>,
) -> Result<LocalConnection, String> {
    let connection = connection.ok_or_else(|| ui().models_service_required().to_owned())?;
    require_local(
        options.remote.is_some(),
        options.token.is_some(),
        connection.local.is_some(),
    )?;
    let service = options
        .local_service()
        .map_err(|_| ui().models_service_required().to_owned())?;
    let active = service
        .status()
        .await
        .map_err(|_| ui().models_service_changed().to_owned())?
        .ok_or_else(|| ui().models_service_changed().to_owned())?;
    if !same_service_endpoint(connection.client.endpoint(), active.endpoint()) {
        return Err(ui().models_service_changed().into());
    }
    if options.config.is_some() && active.identity().config_path != service.config_path() {
        return Err(ui().models_service_changed().into());
    }
    Ok(active)
}

pub(crate) fn same_service_endpoint(client_endpoint: &str, active_endpoint: &str) -> bool {
    let (Some(client), Some(active)) = (
        service_endpoint_url(client_endpoint),
        service_endpoint_url(active_endpoint),
    ) else {
        return false;
    };
    client == active
}

fn service_endpoint_url(endpoint: &str) -> Option<Url> {
    let endpoint = Url::parse(endpoint).ok()?;
    if !matches!(endpoint.scheme(), "http" | "https")
        || endpoint.host_str().is_none()
        || !endpoint.username().is_empty()
        || endpoint.password().is_some()
        || endpoint.query().is_some()
        || endpoint.fragment().is_some()
    {
        return None;
    }
    Some(endpoint)
}

pub(crate) fn require_local(
    remote: bool,
    token: bool,
    connected_local: bool,
) -> Result<(), String> {
    if remote || token || !connected_local {
        Err(ui().models_service_required().into())
    } else {
        Ok(())
    }
}

pub(crate) fn ensure_same_service(
    expected: &ServiceIdentity,
    current: &ServiceIdentity,
) -> Result<(), String> {
    if expected == current {
        Ok(())
    } else {
        Err(ui().models_service_changed().into())
    }
}

pub(crate) async fn wait_for_config(
    connection: Option<&Connection>,
    service: &ServiceIdentity,
    expected_hash: &str,
) -> bool {
    let Some(local) = connection.and_then(|connection| connection.local.as_ref()) else {
        return false;
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match local.status().await {
                Ok(Some(active)) if active.identity() == *service => {
                    if active.status().config_sha256.as_deref() == Some(expected_hash) {
                        return true;
                    }
                }
                Ok(_) => return false,
                Err(_) => {}
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .unwrap_or(false)
}
