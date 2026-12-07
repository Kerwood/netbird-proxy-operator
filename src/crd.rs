//! The ProxyService resource: a LoadBalancer Service exposed through the
//! NetBird reverse proxy.

use kube::CustomResource;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(CustomResource, Deserialize, Serialize, Clone, Debug, PartialEq, JsonSchema)]
#[kube(
    group = "netbird.kerwood.dk",
    version = "v1alpha1",
    kind = "ProxyService",
    namespaced,
    status = "ProxyServiceStatus",
    shortname = "nbps",
    printcolumn = r#"{"name":"Domain","type":"string","jsonPath":".spec.domain"}"#,
    printcolumn = r#"{"name":"Target","type":"string","jsonPath":".status.target"}"#,
    printcolumn = r#"{"name":"Ready","type":"string","jsonPath":".status.conditions[?(@.type==\"Ready\")].status"}"#,
    printcolumn = r#"{"name":"Reason","type":"string","jsonPath":".status.conditions[?(@.type==\"Ready\")].reason"}"#,
    printcolumn = r#"{"name":"Age","type":"date","jsonPath":".metadata.creationTimestamp"}"#
)]
#[serde(rename_all = "camelCase")]
pub struct ProxyServiceSpec {
    /// The Service to expose. It must be of type LoadBalancer: the proxy
    /// reaches it on its LoadBalancer IP, through a NetBird network resource
    /// that covers that IP.
    pub service_ref: ServiceRef,

    /// The public domain, like app.example.com. It must be a domain the
    /// NetBird reverse proxy serves.
    #[schemars(length(min = 1))]
    pub domain: String,

    /// Whether the proxy serves the domain.
    #[serde(default = "yes")]
    #[schemars(default = "yes")]
    pub enabled: bool,

    /// The protocol the proxy speaks to the Service.
    #[serde(default)]
    pub protocol: Protocol,

    /// Send the public domain as the Host header, rather than the Service's address.
    #[serde(default = "yes")]
    #[schemars(default = "yes")]
    pub pass_host_header: bool,

    /// Rewrite the Location header of the Service's redirects, replacing the
    /// Service's address with the public domain. For apps that redirect to
    /// their own address.
    #[serde(default)]
    pub rewrite_redirects: bool,

    /// Skip verifying the Service's TLS certificate, with protocol https.
    #[serde(default)]
    pub skip_tls_verify: bool,

    /// Login with NetBird SSO. On unless disabled.
    #[serde(default)]
    pub sso: Sso,

    /// Who may connect at all, by address, country and CrowdSec reputation.
    #[serde(default)]
    pub access_restrictions: AccessRestrictions,
}

fn yes() -> bool {
    true
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ServiceRef {
    /// The name of a Service in the same namespace.
    #[schemars(length(min = 1))]
    pub name: String,
    /// The Service port to send requests to.
    #[schemars(range(min = 1, max = 65535), extend("format" = "int32"))]
    pub port: u16,
}

#[derive(Deserialize, Serialize, Clone, Copy, Debug, Default, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Protocol {
    #[default]
    Http,
    Https,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Sso {
    /// Whether visitors must log in. Disabling it makes the service public.
    #[serde(default = "yes")]
    #[schemars(default = "yes")]
    pub enabled: bool,
    /// The NetBird groups, by name, whose users may log in. Empty allows every user.
    #[serde(default)]
    pub groups: Vec<String>,
}

impl Default for Sso {
    fn default() -> Self {
        Sso {
            enabled: true,
            groups: Vec::new(),
        }
    }
}

#[derive(Deserialize, Serialize, Clone, Debug, Default, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AccessRestrictions {
    /// ISO 3166-1 alpha-2 country codes, like DK. If set, only these countries may connect.
    #[serde(default)]
    pub allowed_countries: Vec<String>,
    /// Country codes that may not connect.
    #[serde(default)]
    pub blocked_countries: Vec<String>,
    /// If set, only these CIDRs may connect.
    #[serde(default)]
    pub allowed_cidrs: Vec<String>,
    /// CIDRs that may not connect.
    #[serde(default)]
    pub blocked_cidrs: Vec<String>,
    /// CrowdSec IP reputation, if the proxy supports it.
    #[serde(default)]
    pub crowdsec: CrowdSec,
}

#[derive(Deserialize, Serialize, Clone, Copy, Debug, Default, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum CrowdSec {
    #[default]
    Off,
    Observe,
    Enforce,
}

#[derive(Deserialize, Serialize, Clone, Debug, Default, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProxyServiceStatus {
    /// The ID of the NetBird proxy service.
    pub service_id: Option<String>,
    /// The public URL.
    pub url: Option<String>,
    /// The address the proxy sends requests to.
    pub target: Option<String>,
    /// The generation the status is for.
    pub observed_generation: Option<i64>,
    #[serde(default)]
    pub conditions: Vec<Condition>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Condition {
    #[serde(rename = "type")]
    pub type_: String,
    /// True, False or Unknown.
    pub status: String,
    pub reason: String,
    pub message: String,
    /// RFC 3339.
    pub last_transition_time: String,
}
