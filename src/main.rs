//! A Kubernetes operator that exposes LoadBalancer Services through the
//! NetBird reverse proxy, with SSO and access restrictions, from ProxyService
//! resources.
//!
//! Run without arguments to start the operator. `crd` prints the CRD.

mod crd;
mod netbird;
mod reconcile;

use std::{sync::Arc, time::Duration};

use anyhow::{Context as _, bail};
use futures::StreamExt;
use k8s_openapi::api::core::v1::Service;
use kube::{
    Api, Client, CustomResourceExt, ResourceExt,
    runtime::{Controller, reflector::ObjectRef, watcher},
};
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;

use crate::{crd::ProxyService, reconcile::Context};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    match std::env::args().nth(1).as_deref() {
        None => run().await,
        // JSON rather than YAML: Kubernetes reads YAML 1.1, where the
        // CrowdSec mode off would be the boolean false. JSON is valid YAML.
        Some("crd") => {
            println!("{}", serde_json::to_string_pretty(&ProxyService::crd())?);
            Ok(())
        }
        Some(other) => bail!("unknown command {other:?}, the only command is crd"),
    }
}

fn env(name: &str) -> anyhow::Result<String> {
    let v = std::env::var(name).with_context(|| format!("{name} must be set"))?;
    if v.trim().is_empty() {
        bail!("{name} must not be empty");
    }
    Ok(v.trim().to_string())
}

/// The cluster's name. No dots, which separate the parts of proxy service names.
fn cluster_name() -> anyhow::Result<String> {
    let name = env("CLUSTER_NAME")?;
    if name.contains('.') {
        bail!("CLUSTER_NAME must not contain dots");
    }
    Ok(name)
}

async fn run() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")))
        .init();
    let resync = match std::env::var("RESYNC_SECONDS") {
        Ok(s) => Duration::from_secs(s.parse().context("RESYNC_SECONDS must be a number of seconds")?),
        Err(_) => Duration::from_secs(300),
    };
    let management_url = env("NETBIRD_MANAGEMENT_URL")?;
    let ctx = Arc::new(Context {
        kube: Client::try_default().await.context("connecting to Kubernetes")?,
        netbird: netbird::Client::new(&management_url, env("NETBIRD_API_KEY")?)?,
        cluster: cluster_name()?,
        resync,
    });
    info!(
        management_url,
        cluster = ctx.cluster,
        resync_seconds = resync.as_secs(),
        "starting"
    );

    let controller = Controller::new(
        Api::<ProxyService>::all(ctx.kube.clone()),
        watcher::Config::default(),
    );
    // A Service change, like getting its LoadBalancer IP, reconciles the
    // ProxyServices that point at it.
    let proxies = controller.store();
    controller
        .watches(
            Api::<Service>::all(ctx.kube.clone()),
            watcher::Config::default(),
            move |svc| {
                let (name, namespace) = (svc.name_any(), svc.namespace());
                proxies
                    .state()
                    .into_iter()
                    .filter(|p| p.namespace() == namespace && p.spec.service_ref.name == name)
                    .map(|p| ObjectRef::from_obj(&*p))
                    .collect::<Vec<_>>()
            },
        )
        .shutdown_on_signal()
        .run(reconcile::reconcile, reconcile::error_policy, ctx)
        .for_each(|res| async move {
            if let Err(e) = res {
                warn!("{e}");
            }
        })
        .await;
    info!("stopped");
    Ok(())
}
