//! The parts of the NetBird management API the operator uses: reverse proxy
//! services, groups, and network resources.

use reqwest::{Method, StatusCode};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    #[error("NetBird API request failed: {0}")]
    Http(#[from] reqwest::Error),
    #[error("NetBird API {method} {path}: {status}: {message}")]
    Status {
        method: Method,
        path: String,
        status: StatusCode,
        message: String,
    },
}

pub struct Client {
    http: reqwest::Client,
    base: String,
    token: String,
}

impl Client {
    pub fn new(management_url: &str, token: String) -> Result<Self, ApiError> {
        let http = reqwest::Client::builder()
            .user_agent(concat!("netbird-proxy-operator/", env!("CARGO_PKG_VERSION")))
            .timeout(std::time::Duration::from_secs(30))
            .build()?;
        Ok(Client {
            http,
            base: management_url.trim_end_matches('/').to_string(),
            token,
        })
    }

    async fn call<B: Serialize, T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<&B>,
    ) -> Result<Option<T>, ApiError> {
        let mut req = self
            .http
            .request(method.clone(), format!("{}{path}", self.base))
            .header("Authorization", format!("Token {}", self.token))
            .header("Accept", "application/json");
        if let Some(body) = body {
            req = req.json(body);
        }
        let resp = req.send().await?;
        let status = resp.status();
        if status == StatusCode::NOT_FOUND && method == Method::DELETE {
            return Ok(None);
        }
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            // Errors are like {"message": "...", "code": 404}.
            let message = serde_json::from_str::<serde_json::Value>(&text)
                .ok()
                .and_then(|v| v.get("message").and_then(|m| m.as_str()).map(str::to_string))
                .unwrap_or(text);
            return Err(ApiError::Status {
                method,
                path: path.to_string(),
                status,
                message,
            });
        }
        if method == Method::DELETE {
            return Ok(None);
        }
        Ok(Some(resp.json().await?))
    }

    async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T, ApiError> {
        Ok(self
            .call::<(), T>(Method::GET, path, None)
            .await?
            .expect("GET returns a body"))
    }

    pub async fn services(&self) -> Result<Vec<Service>, ApiError> {
        self.get("/api/reverse-proxies/services").await
    }

    pub async fn create_service(&self, req: &ServiceRequest) -> Result<Service, ApiError> {
        Ok(self
            .call(Method::POST, "/api/reverse-proxies/services", Some(req))
            .await?
            .expect("POST returns a body"))
    }

    /// Replaces the whole service: anything not in the request is cleared.
    pub async fn update_service(&self, id: &str, req: &ServiceRequest) -> Result<Service, ApiError> {
        Ok(self
            .call(
                Method::PUT,
                &format!("/api/reverse-proxies/services/{id}"),
                Some(req),
            )
            .await?
            .expect("PUT returns a body"))
    }

    /// Deletes a service. One that is already gone is not an error.
    pub async fn delete_service(&self, id: &str) -> Result<(), ApiError> {
        self.call::<(), serde_json::Value>(
            Method::DELETE,
            &format!("/api/reverse-proxies/services/{id}"),
            None,
        )
        .await?;
        Ok(())
    }

    pub async fn groups(&self) -> Result<Vec<Group>, ApiError> {
        self.get("/api/groups").await
    }

    /// Every network resource, of every network.
    pub async fn resources(&self) -> Result<Vec<Resource>, ApiError> {
        let networks: Vec<Network> = self.get("/api/networks").await?;
        let mut all = Vec::new();
        for n in networks {
            all.extend(
                self.get::<Vec<Resource>>(&format!("/api/networks/{}/resources", n.id))
                    .await?,
            );
        }
        Ok(all)
    }
}

/// A reverse proxy service, as the API returns it. Only the fields the
/// operator reads.
#[derive(Deserialize, Debug, Clone, PartialEq)]
pub struct Service {
    pub id: String,
    pub name: String,
    pub domain: String,
}

#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct ServiceRequest {
    pub name: String,
    pub domain: String,
    pub enabled: bool,
    pub mode: &'static str,
    pub pass_host_header: bool,
    pub rewrite_redirects: bool,
    pub targets: Vec<Target>,
    pub auth: Auth,
    pub access_restrictions: AccessRestrictions,
}

#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct Target {
    pub enabled: bool,
    pub target_type: &'static str,
    pub target_id: String,
    pub host: String,
    pub port: u16,
    pub protocol: &'static str,
    pub options: TargetOptions,
}

#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct TargetOptions {
    pub skip_tls_verify: bool,
}

#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct Auth {
    pub bearer_auth: BearerAuth,
}

/// SSO login.
#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct BearerAuth {
    pub enabled: bool,
    pub distribution_groups: Vec<String>,
}

#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct AccessRestrictions {
    pub allowed_countries: Vec<String>,
    pub blocked_countries: Vec<String>,
    pub allowed_cidrs: Vec<String>,
    pub blocked_cidrs: Vec<String>,
    pub crowdsec_mode: &'static str,
}

#[derive(Deserialize, Debug, Clone)]
pub struct Group {
    pub id: String,
    pub name: String,
}

#[derive(Deserialize, Debug, Clone)]
struct Network {
    id: String,
}

#[derive(Deserialize, Debug, Clone, PartialEq)]
pub struct Resource {
    pub id: String,
    pub name: String,
    /// host, subnet or domain.
    #[serde(rename = "type")]
    pub type_: String,
    /// Like 10.5.10.0/24, or a domain for type domain.
    pub address: String,
    #[serde(default = "enabled")]
    pub enabled: bool,
}

fn enabled() -> bool {
    true
}
