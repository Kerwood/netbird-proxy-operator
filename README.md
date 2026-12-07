# netbird-proxy-operator

A Kubernetes operator that exposes LoadBalancer Services through the
[NetBird reverse proxy](https://docs.netbird.io/manage/reverse-proxy), with
NetBird SSO and access restrictions, from `ProxyService` resources.

The proxy reaches a Service on its LoadBalancer IP, through a NetBird network
resource that covers that IP: a subnet resource for the cluster's LoadBalancer
pool, routed by a NetBird routing peer that can reach it. The operator doesn't
run routing peers itself.

Every option, with its default where it has one:

```yaml
apiVersion: netbird.kerwood.dk/v1alpha1
kind: ProxyService
metadata:
  name: whoami
  namespace: demo
spec:
  # The Service to expose: a LoadBalancer Service in the same namespace, and
  # the Service port the proxy sends requests to. Required.
  serviceRef:
    name: whoami
    port: 80

  # The public domain. It must be a domain the NetBird reverse proxy serves.
  # Required.
  domain: whoami.example.com

  # Whether the proxy serves the domain. False keeps the service in NetBird,
  # but switched off.
  enabled: true                   # default true

  # What the proxy speaks to the Service: http or https.
  protocol: http                  # default http

  # Don't verify the Service's TLS certificate. Only used with protocol https.
  skipTlsVerify: false            # default false

  # Send the public domain as the Host header, rather than the Service's address.
  passHostHeader: true            # default true

  # Rewrite the Location header of the Service's redirects, replacing the
  # Service's address with the public domain. For apps that redirect to their
  # own address, like http://10.0.100.10/login.
  rewriteRedirects: false         # default false

  # Login with NetBird SSO.
  sso:
    # Visitors must log in. False makes the service public to anyone.
    enabled: true                 # default true
    # NetBird groups, by name, whose users may log in. Empty allows every user.
    groups: [Admins]              # default []

  # Who may connect at all, checked before the login.
  accessRestrictions:
    # ISO 3166-1 alpha-2 country codes. If set, only these countries may connect.
    allowedCountries: [DK, SE]    # default []
    # Countries that may not connect.
    blockedCountries: []          # default []
    # If set, only these client address ranges may connect.
    allowedCidrs: []              # default []
    # Client address ranges that may not connect.
    blockedCidrs: [203.0.113.0/24]  # default []
    # CrowdSec IP reputation, if the proxy supports it: off, observe or enforce.
    crowdsec: enforce             # default off
```

The smallest ProxyService, with SSO for every user and no other restrictions:

```yaml
apiVersion: netbird.kerwood.dk/v1alpha1
kind: ProxyService
metadata:
  name: whoami
  namespace: demo
spec:
  serviceRef:
    name: whoami
    port: 80
  domain: whoami.example.com
```

```
$ kubectl get proxyservices -A
NAMESPACE   NAME     DOMAIN               TARGET           READY   REASON   AGE
demo        whoami   whoami.example.com   10.0.100.10:80   True    Synced   2m
```

## The ProxyService

| Field | Default | |
|---|---|---|
| `serviceRef.name`, `serviceRef.port` | | The Service and its port. It must be of type LoadBalancer. |
| `domain` | | A domain the NetBird reverse proxy serves. |
| `enabled` | `true` | Whether the proxy serves it. |
| `protocol` | `http` | `http` or `https`, what the proxy speaks to the Service. |
| `skipTlsVerify` | `false` | Don't verify the Service's certificate, with `https`. |
| `passHostHeader` | `true` | Send the public domain as the Host header. |
| `rewriteRedirects` | `false` | Rewrite the Location header of the Service's redirects to the public domain. |
| `sso.enabled` | `true` | Visitors must log in with NetBird SSO. **Set it to false to make the service public.** |
| `sso.groups` | `[]` | NetBird groups, by name, whose users may log in. Empty allows every user. It checks the groups of the user, so the group must have users in it: the built-in `All` group holds every peer, but no users, and limiting to it denies everyone. |
| `accessRestrictions.allowedCountries`, `blockedCountries` | `[]` | ISO country codes, like `DK`. |
| `accessRestrictions.allowedCidrs`, `blockedCidrs` | `[]` | Client address ranges. |
| `accessRestrictions.crowdsec` | `off` | `off`, `observe` or `enforce`, if the proxy supports CrowdSec. |

The `Ready` condition says why a ProxyService isn't synced, like
`NoLoadBalancerIP` while the Service waits for its IP, `NoNetworkResource` when
no NetBird resource covers the IP, `UnknownGroup` or `DomainInUse`.

## How it works

- The ProxyService is the source of truth. Every sync replaces the whole proxy
  service, and every ProxyService is synced again every 5 minutes, which undoes
  changes made in the NetBird dashboard.
- Proxy services are named `k8s.<cluster>.<namespace>.<name>`. The operator
  only changes and deletes services with its own names, and a domain used by
  any other service is reported as `DomainInUse`, never taken over. Since
  cluster names can't have dots, `k8s.<cluster>.` is the prefix of exactly one
  cluster's services: when a cluster is deleted without deleting its
  ProxyServices first, its proxy services can be cleaned up by that prefix.
- When the Service's LoadBalancer IP changes, the target follows it.
- Deleting the ProxyService deletes the proxy service. A finalizer holds the
  ProxyService until that worked, so it waits while the NetBird API is down.

## Install

```sh
kubectl create namespace netbird
kubectl -n netbird create secret generic netbird-mgmt-api-key --from-literal=NB_API_KEY=<token>
helm install netbird-proxy-operator chart -n netbird \
  --set managementURL=https://netbird.example.com \
  --set clusterName=my-cluster
```

The token is the access token of a NetBird service user that may manage reverse
proxy services. See [values.yaml](chart/values.yaml)
for the rest.

## Development

Building, checking and releasing run in [Dagger](https://dagger.io), the module
in `.dagger/`, both locally and in the Github workflows. Only the Dagger CLI and
podman are needed: the crates need Rust 1.95 or newer, which runs in the build
container.

```sh
just check   # Tests, clippy, the format check and the CRD check, as on a PR
just format  # Format the code
just crd     # Regenerate the CRD from the Rust types, after changing src/crd.rs
just image   # Build the image and load it into podman
just run     # Run it against $KUBECONFIG, with NETBIRD_MANAGEMENT_URL, NETBIRD_API_KEY and CLUSTER_NAME set
```

`dagger functions` lists everything the module can do.

The CRD is printed as JSON, which is valid YAML: Kubernetes reads YAML 1.1,
where the CrowdSec mode `off` would be the boolean false.

## Releasing

Bump `version` in Cargo.toml, and `appVersion` in chart/Chart.yaml to the same
version, then merge to main. The release workflow pushes the image as
`ghcr.io/kerwood/netbird-proxy-operator:<version>` and `:latest`, and creates the
Github release `v<version>`. It fails if the tag exists, or the versions differ.
A pull request titled `release: ...` checks that before merging.

The chart is released from the [helm-charts](https://github.com/kerwood/helm-charts)
repo, which has this repo as a submodule. A new chart `version` starts its
release workflow.
