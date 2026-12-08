//! Reconciles a ProxyService: makes the NetBird proxy service match it, and
//! deletes the proxy service when the ProxyService is deleted.
//!
//! The decisions are pure functions at the bottom, so they can be tested
//! without Kubernetes or NetBird.

use std::{
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::Duration,
};

use chrono::{SecondsFormat, Utc};
use ipnet::IpNet;
use k8s_openapi::api::core::v1::Service as KubeService;
use kube::{
    Api, Client, ResourceExt,
    api::{Patch, PatchParams},
    runtime::{
        controller::Action,
        finalizer::{Event, finalizer},
    },
};
use serde_json::json;
use tracing::{info, warn};

use crate::{
    crd::{Condition, CrowdSec, Protocol, ProxyService, ProxyServiceSpec},
    netbird::{self, Resource, Service, ServiceRequest},
};

pub const FINALIZER: &str = "netbird.kerwood.dk/cleanup";

/// How long to wait before trying again when the ProxyService can't be
/// synced yet, like while the Service waits for its LoadBalancer IP, which
/// usually takes seconds.
const NOT_READY_RETRY: Duration = Duration::from_secs(15);

pub struct Context {
    pub kube: Client,
    pub netbird: netbird::Client,
    /// Part of the name of every proxy service the operator creates, so
    /// services of different clusters never collide.
    pub cluster: String,
    /// How often a synced ProxyService is synced again, which undoes changes
    /// made to its proxy service in the dashboard.
    pub resync: Duration,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Kube(#[from] kube::Error),
    #[error("{0}")]
    NetBird(#[from] netbird::ApiError),
    /// Something the user must fix, or wait for. Reported in the status
    /// and retried, but not logged as an error.
    #[error("{1}")]
    NotReady(&'static str, String),
    #[error("finalizer: {0}")]
    Finalizer(#[source] Box<kube::runtime::finalizer::Error<Error>>),
}

impl Error {
    fn reason(&self) -> &'static str {
        match self {
            Error::Kube(_) => "KubernetesError",
            Error::NetBird(_) => "NetBirdError",
            Error::NotReady(reason, _) => reason,
            Error::Finalizer(_) => "FinalizerError",
        }
    }
}

fn not_ready(reason: &'static str, message: impl Into<String>) -> Error {
    Error::NotReady(reason, message.into())
}

/// The name of the proxy service of a ProxyService. It marks the service as
/// managed by this operator, which never touches services with other names.
///
/// Dots separate the parts: cluster names and namespaces can't have dots, so
/// k8s.<cluster>. is the prefix of exactly one cluster's services. A tool that
/// deletes a cluster can clean up its services by that prefix.
pub fn owner_name(cluster: &str, namespace: &str, name: &str) -> String {
    format!("k8s.{cluster}.{namespace}.{name}")
}

pub async fn reconcile(ps: Arc<ProxyService>, ctx: Arc<Context>) -> Result<Action, Error> {
    let api: Api<ProxyService> = Api::namespaced(ctx.kube.clone(), &ps.namespace().unwrap_or_default());
    // The watch's copy can be behind, like while the watch catches up after
    // the API was unreachable. A deletion it hasn't seen yet would then be
    // synced as if nothing happened, so the ProxyService is read again.
    let Some(ps) = api.get_opt(&ps.name_any()).await? else {
        return Ok(Action::await_change());
    };
    finalizer(&api, FINALIZER, Arc::new(ps), |event| {
        let (api, ctx) = (&api, &ctx);
        async move {
            match event {
                Event::Apply(ps) => apply(&ps, ctx, api).await,
                Event::Cleanup(ps) => cleanup(&ps, ctx).await,
            }
        }
    })
    .await
    .map_err(|e| Error::Finalizer(Box::new(e)))
}

pub fn error_policy(ps: Arc<ProxyService>, err: &Error, _ctx: Arc<Context>) -> Action {
    warn!(proxyservice = %ps.name_any(), namespace = ps.namespace().unwrap_or_default(), error = %err, "reconcile failed");
    Action::requeue(Duration::from_secs(30))
}

/// The result of a sync, for the status.
struct Synced {
    service_id: String,
    url: String,
    target: String,
}

async fn apply(ps: &ProxyService, ctx: &Context, api: &Api<ProxyService>) -> Result<Action, Error> {
    match sync(ps, ctx).await {
        Ok(synced) => {
            set_status(
                api,
                ps,
                Some(synced),
                "True",
                "Synced",
                "The NetBird proxy service is up to date.",
            )
            .await?;
            Ok(Action::requeue(ctx.resync))
        }
        Err(err @ Error::NotReady(..)) => {
            info!(proxyservice = %ps.name_any(), reason = err.reason(), "not ready: {err}");
            set_status(api, ps, None, "False", err.reason(), &err.to_string()).await?;
            Ok(Action::requeue(NOT_READY_RETRY))
        }
        Err(err) => {
            // Report it, but the error is what matters.
            let _ = set_status(api, ps, None, "False", err.reason(), &err.to_string()).await;
            Err(err)
        }
    }
}

async fn sync(ps: &ProxyService, ctx: &Context) -> Result<Synced, Error> {
    let namespace = ps.namespace().unwrap_or_default();
    let spec = &ps.spec;

    let services: Api<KubeService> = Api::namespaced(ctx.kube.clone(), &namespace);
    let svc = services.get_opt(&spec.service_ref.name).await?.ok_or_else(|| {
        not_ready(
            "ServiceNotFound",
            format!("The Service {} doesn't exist.", spec.service_ref.name),
        )
    })?;
    let ip = load_balancer_ip(&svc, spec.service_ref.port)?;

    let resources = ctx.netbird.resources().await?;
    let resource = pick_resource(ip, &resources).ok_or_else(|| {
        not_ready("NoNetworkResource", format!("No enabled NetBird network resource covers {ip}. Add a host or subnet resource for the LoadBalancer IPs."))
    })?;

    let group_ids = if spec.sso.enabled && !spec.sso.groups.is_empty() {
        resolve_groups(&spec.sso.groups, &ctx.netbird.groups().await?)?
    } else {
        Vec::new()
    };

    let owner = owner_name(&ctx.cluster, &namespace, &ps.name_any());
    let req = build_request(spec, &owner, ip, resource, group_ids);

    let existing = ctx.netbird.services().await?;
    let status_id = ps.status.as_ref().and_then(|s| s.service_id.as_deref());
    let service = match match_service(&existing, status_id, &spec.domain, &owner)? {
        Some(current) => ctx.netbird.update_service(&current.id, &req).await?,
        None => {
            let created = ctx.netbird.create_service(&req).await?;
            info!(proxyservice = %ps.name_any(), namespace, domain = spec.domain, id = created.id, "created NetBird proxy service");
            created
        }
    };

    Ok(Synced {
        service_id: service.id,
        url: format!("https://{}", spec.domain),
        target: SocketAddr::new(ip, spec.service_ref.port).to_string(),
    })
}

async fn cleanup(ps: &ProxyService, ctx: &Context) -> Result<Action, Error> {
    let owner = owner_name(&ctx.cluster, &ps.namespace().unwrap_or_default(), &ps.name_any());
    let status_id = ps.status.as_ref().and_then(|s| s.service_id.as_deref());
    for s in ctx.netbird.services().await? {
        if Some(s.id.as_str()) == status_id || s.name == owner {
            ctx.netbird.delete_service(&s.id).await?;
            info!(proxyservice = %ps.name_any(), domain = s.domain, id = s.id, "deleted NetBird proxy service");
        }
    }
    Ok(Action::await_change())
}

/// Writes the status, unless it is unchanged. The Ready condition keeps its
/// transition time while its status stays the same, so an unchanged status
/// is a no-op and doesn't trigger another reconcile.
async fn set_status(
    api: &Api<ProxyService>,
    ps: &ProxyService,
    synced: Option<Synced>,
    ready: &str,
    reason: &str,
    message: &str,
) -> Result<(), Error> {
    let old = ps.status.clone().unwrap_or_default();
    let mut status = old.clone();
    if let Some(s) = synced {
        status.service_id = Some(s.service_id);
        status.url = Some(s.url);
        status.target = Some(s.target);
    }
    status.observed_generation = ps.metadata.generation;
    let since = old
        .conditions
        .iter()
        .find(|c| c.type_ == "Ready" && c.status == ready)
        .map(|c| c.last_transition_time.clone())
        .unwrap_or_else(|| Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true));
    status.conditions = vec![Condition {
        type_: "Ready".into(),
        status: ready.into(),
        reason: reason.into(),
        message: message.into(),
        last_transition_time: since,
    }];
    if status == old {
        return Ok(());
    }
    api.patch_status(
        &ps.name_any(),
        &PatchParams::default(),
        &Patch::Merge(json!({ "status": status })),
    )
    .await?;
    Ok(())
}

/// The LoadBalancer IP of a Service, which must have the given port.
fn load_balancer_ip(svc: &KubeService, port: u16) -> Result<IpAddr, Error> {
    let name = svc.name_any();
    let spec = svc.spec.as_ref();
    if spec.and_then(|s| s.type_.as_deref()) != Some("LoadBalancer") {
        return Err(not_ready(
            "NotLoadBalancer",
            format!("The Service {name} must be of type LoadBalancer."),
        ));
    }
    let ports = spec.and_then(|s| s.ports.as_ref());
    if !ports.is_some_and(|ps| ps.iter().any(|p| p.port == i32::from(port))) {
        return Err(not_ready(
            "PortNotFound",
            format!("The Service {name} has no port {port}."),
        ));
    }
    svc.status
        .as_ref()
        .and_then(|s| s.load_balancer.as_ref())
        .and_then(|lb| lb.ingress.as_ref())
        .and_then(|ingress| ingress.iter().find_map(|i| i.ip.as_deref()?.parse().ok()))
        .ok_or_else(|| {
            not_ready(
                "NoLoadBalancerIP",
                format!("The Service {name} has no LoadBalancer IP yet."),
            )
        })
}

/// The enabled host or subnet resource that covers the IP. The most specific
/// one wins, when several do.
fn pick_resource(ip: IpAddr, resources: &[Resource]) -> Option<&Resource> {
    resources
        .iter()
        .filter(|r| r.enabled && (r.type_ == "subnet" || r.type_ == "host"))
        .filter_map(|r| {
            let net: IpNet = r
                .address
                .parse()
                .or_else(|_| r.address.parse::<IpAddr>().map(IpNet::from))
                .ok()?;
            net.contains(&ip).then_some((net.prefix_len(), r))
        })
        .max_by_key(|(len, _)| *len)
        .map(|(_, r)| r)
}

/// The IDs of the named groups.
fn resolve_groups(names: &[String], groups: &[netbird::Group]) -> Result<Vec<String>, Error> {
    let mut ids = Vec::new();
    let mut unknown = Vec::new();
    for name in names {
        match groups.iter().find(|g| &g.name == name) {
            Some(g) => ids.push(g.id.clone()),
            None => unknown.push(name.as_str()),
        }
    }
    if !unknown.is_empty() {
        return Err(not_ready(
            "UnknownGroup",
            format!("No NetBird group called {}.", unknown.join(", ")),
        ));
    }
    Ok(ids)
}

/// The full proxy service. Everything is always sent, since an update
/// replaces the whole service: the ProxyService is the source of truth.
fn build_request(
    spec: &ProxyServiceSpec,
    owner: &str,
    ip: IpAddr,
    resource: &Resource,
    group_ids: Vec<String>,
) -> ServiceRequest {
    let r = &spec.access_restrictions;
    ServiceRequest {
        name: owner.to_string(),
        domain: spec.domain.clone(),
        enabled: spec.enabled,
        mode: "http",
        pass_host_header: spec.pass_host_header,
        rewrite_redirects: spec.rewrite_redirects,
        targets: vec![netbird::Target {
            enabled: true,
            target_type: if resource.type_ == "host" {
                "host"
            } else {
                "subnet"
            },
            target_id: resource.id.clone(),
            host: ip.to_string(),
            port: spec.service_ref.port,
            protocol: match spec.protocol {
                Protocol::Http => "http",
                Protocol::Https => "https",
            },
            options: netbird::TargetOptions {
                skip_tls_verify: spec.skip_tls_verify,
            },
        }],
        auth: netbird::Auth {
            bearer_auth: netbird::BearerAuth {
                enabled: spec.sso.enabled,
                distribution_groups: group_ids,
            },
        },
        access_restrictions: netbird::AccessRestrictions {
            allowed_countries: r.allowed_countries.clone(),
            blocked_countries: r.blocked_countries.clone(),
            allowed_cidrs: r.allowed_cidrs.clone(),
            blocked_cidrs: r.blocked_cidrs.clone(),
            crowdsec_mode: match r.crowdsec {
                CrowdSec::Off => "off",
                CrowdSec::Observe => "observe",
                CrowdSec::Enforce => "enforce",
            },
        },
    }
}

/// The existing proxy service of a ProxyService: the one in its status, or
/// else the one with its owner name. Any other service on the same domain is
/// a conflict, since the operator never takes over services it didn't create.
fn match_service<'a>(
    services: &'a [Service],
    status_id: Option<&str>,
    domain: &str,
    owner: &str,
) -> Result<Option<&'a Service>, Error> {
    let ours = services
        .iter()
        .find(|s| Some(s.id.as_str()) == status_id)
        .or_else(|| services.iter().find(|s| s.name == owner));
    if let Some(other) = services
        .iter()
        .find(|s| s.domain == domain && Some(&s.id) != ours.map(|o| &o.id))
    {
        return Err(not_ready(
            "DomainInUse",
            format!(
                "The domain {domain} is used by the NetBird proxy service {}, which this ProxyService doesn't own.",
                other.name
            ),
        ));
    }
    Ok(ours)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crd::{AccessRestrictions, ServiceRef, Sso};
    use k8s_openapi::api::core::v1::{
        LoadBalancerIngress, LoadBalancerStatus, ServicePort, ServiceSpec, ServiceStatus,
    };

    fn resource(id: &str, type_: &str, address: &str, enabled: bool) -> Resource {
        Resource {
            id: id.into(),
            name: id.into(),
            type_: type_.into(),
            address: address.into(),
            enabled,
        }
    }

    fn service(id: &str, name: &str, domain: &str) -> Service {
        Service {
            id: id.into(),
            name: name.into(),
            domain: domain.into(),
        }
    }

    fn spec() -> ProxyServiceSpec {
        ProxyServiceSpec {
            service_ref: ServiceRef {
                name: "whoami".into(),
                port: 80,
            },
            domain: "whoami.example.com".into(),
            enabled: true,
            protocol: Protocol::Http,
            pass_host_header: true,
            rewrite_redirects: false,
            skip_tls_verify: false,
            sso: Sso::default(),
            access_restrictions: AccessRestrictions::default(),
        }
    }

    #[test]
    fn picks_the_most_specific_enabled_resource() {
        let ip: IpAddr = "10.0.100.10".parse().unwrap();
        let resources = vec![
            resource("wide", "subnet", "10.0.0.0/8", true),
            resource("lb", "subnet", "10.0.96.0/19", true),
            resource("off", "subnet", "10.0.100.0/24", false),
            resource("home", "subnet", "10.5.10.10/24", true),
            resource("dns", "domain", "example.com", true),
        ];
        assert_eq!(pick_resource(ip, &resources).unwrap().id, "lb");
        assert!(pick_resource("192.168.1.1".parse().unwrap(), &resources).is_none());
    }

    #[test]
    fn resource_addresses_may_have_host_bits_or_no_prefix() {
        // The dashboard stores what was typed, like 10.5.10.10/24.
        let resources = vec![
            resource("home", "subnet", "10.5.10.10/24", true),
            resource("dns", "host", "10.5.10.53", true),
        ];
        assert_eq!(
            pick_resource("10.5.10.200".parse().unwrap(), &resources)
                .unwrap()
                .id,
            "home"
        );
        assert_eq!(
            pick_resource("10.5.10.53".parse().unwrap(), &resources)
                .unwrap()
                .id,
            "dns"
        );
    }

    #[test]
    fn resolves_group_names() {
        let groups = vec![
            netbird::Group {
                id: "g1".into(),
                name: "Admins".into(),
            },
            netbird::Group {
                id: "g2".into(),
                name: "All".into(),
            },
        ];
        assert_eq!(
            resolve_groups(&["All".into(), "Admins".into()], &groups).unwrap(),
            vec!["g2", "g1"]
        );
        let err = resolve_groups(&["Admins".into(), "Nope".into()], &groups).unwrap_err();
        assert_eq!(err.reason(), "UnknownGroup");
        assert!(err.to_string().contains("Nope"));
    }

    #[test]
    fn builds_the_full_request() {
        let mut s = spec();
        s.protocol = Protocol::Https;
        s.skip_tls_verify = true;
        s.rewrite_redirects = true;
        s.access_restrictions.allowed_countries = vec!["DK".into()];
        s.access_restrictions.crowdsec = CrowdSec::Enforce;
        let lb = resource("lb", "subnet", "10.0.96.0/19", true);
        let req = build_request(
            &s,
            "k8s.banana.demo.whoami",
            "10.0.100.10".parse().unwrap(),
            &lb,
            vec!["g1".into()],
        );
        let json = serde_json::to_value(&req).unwrap();
        assert_eq!(
            json,
            json!({
                "name": "k8s.banana.demo.whoami",
                "domain": "whoami.example.com",
                "enabled": true,
                "mode": "http",
                "pass_host_header": true,
                "rewrite_redirects": true,
                "targets": [{
                    "enabled": true, "target_type": "subnet", "target_id": "lb", "host": "10.0.100.10",
                    "port": 80, "protocol": "https", "options": { "skip_tls_verify": true }
                }],
                "auth": { "bearer_auth": { "enabled": true, "distribution_groups": ["g1"] } },
                "access_restrictions": {
                    "allowed_countries": ["DK"], "blocked_countries": [], "allowed_cidrs": [], "blocked_cidrs": [],
                    "crowdsec_mode": "enforce"
                }
            })
        );
    }

    #[test]
    fn sso_is_on_by_default_and_only_off_when_disabled() {
        let s: ProxyServiceSpec = serde_json::from_value(json!({
            "serviceRef": { "name": "whoami", "port": 80 },
            "domain": "whoami.example.com"
        }))
        .unwrap();
        assert!(s.sso.enabled && s.enabled && s.pass_host_header && !s.rewrite_redirects);
        let lb = resource("lb", "host", "10.0.100.10/32", true);
        let req = build_request(&s, "o", "10.0.100.10".parse().unwrap(), &lb, vec![]);
        assert!(req.auth.bearer_auth.enabled);
        assert_eq!(req.targets[0].target_type, "host");
        assert_eq!(req.access_restrictions.crowdsec_mode, "off");

        let public: ProxyServiceSpec = serde_json::from_value(json!({
            "serviceRef": { "name": "whoami", "port": 80 },
            "domain": "whoami.example.com",
            "sso": { "enabled": false }
        }))
        .unwrap();
        assert!(!public.sso.enabled);
    }

    #[test]
    fn matches_the_existing_service() {
        let owner = "k8s.banana.demo.whoami";
        let services = vec![
            service("1", "gocron.tunnelr.net", "gocron.tunnelr.net"),
            service("2", owner, "whoami.example.com"),
        ];
        // By the ID in the status.
        assert_eq!(
            match_service(&services, Some("2"), "whoami.example.com", owner)
                .unwrap()
                .unwrap()
                .id,
            "2"
        );
        // By the owner name, when the status is lost.
        assert_eq!(
            match_service(&services, None, "whoami.example.com", owner)
                .unwrap()
                .unwrap()
                .id,
            "2"
        );
        // A changed domain updates the same service.
        assert_eq!(
            match_service(&services, Some("2"), "new.example.com", owner)
                .unwrap()
                .unwrap()
                .id,
            "2"
        );
        // Nothing yet.
        assert!(
            match_service(&services, None, "new.example.com", "k8s.banana.demo.other")
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn never_takes_over_a_domain_it_doesnt_own() {
        let services = vec![service("1", "gocron.tunnelr.net", "gocron.tunnelr.net")];
        let err = match_service(&services, None, "gocron.tunnelr.net", "k8s.banana.demo.gocron").unwrap_err();
        assert_eq!(err.reason(), "DomainInUse");
        assert!(err.to_string().contains("gocron.tunnelr.net"));
    }

    fn kube_service(type_: &str, port: i32, ip: Option<&str>) -> KubeService {
        KubeService {
            metadata: kube::api::ObjectMeta {
                name: Some("whoami".into()),
                ..Default::default()
            },
            spec: Some(ServiceSpec {
                type_: Some(type_.into()),
                ports: Some(vec![ServicePort {
                    port,
                    ..Default::default()
                }]),
                ..Default::default()
            }),
            status: Some(ServiceStatus {
                load_balancer: Some(LoadBalancerStatus {
                    ingress: ip.map(|ip| {
                        vec![LoadBalancerIngress {
                            ip: Some(ip.into()),
                            ..Default::default()
                        }]
                    }),
                }),
                ..Default::default()
            }),
        }
    }

    #[test]
    fn reads_the_load_balancer_ip() {
        assert_eq!(
            load_balancer_ip(&kube_service("LoadBalancer", 80, Some("10.0.100.10")), 80)
                .unwrap()
                .to_string(),
            "10.0.100.10"
        );
        assert_eq!(
            load_balancer_ip(&kube_service("LoadBalancer", 80, None), 80)
                .unwrap_err()
                .reason(),
            "NoLoadBalancerIP"
        );
        assert_eq!(
            load_balancer_ip(&kube_service("ClusterIP", 80, None), 80)
                .unwrap_err()
                .reason(),
            "NotLoadBalancer"
        );
        assert_eq!(
            load_balancer_ip(&kube_service("LoadBalancer", 8080, Some("10.0.100.10")), 80)
                .unwrap_err()
                .reason(),
            "PortNotFound"
        );
    }

    #[test]
    fn owner_names_include_the_cluster() {
        assert_eq!(owner_name("banana", "demo", "whoami"), "k8s.banana.demo.whoami");
        // A cluster whose name starts with another's doesn't share its prefix.
        assert!(!owner_name("banana-2", "demo", "whoami").starts_with("k8s.banana."));
    }
}
