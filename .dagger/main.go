// Builds, checks and releases the netbird-proxy-operator.
//
// Every check returns its output: Dagger only runs a pipeline when a result is
// asked for, so a function that returns nothing would never run its checks.

package main

import (
	"context"
	"dagger/netbird-proxy-operator/internal/dagger"
	"fmt"
	"time"
)

const (
	// The crates need Rust 1.95 or newer.
	rustImage = "rust:1.100-alpine"
	imageRepo = "ghcr.io/kerwood/netbird-proxy-operator"
	// The user the operator runs as. Numeric in the image, so Kubernetes can
	// check runAsNonRoot.
	runtimeUID = "65532"
)

type NetbirdProxyOperator struct{}

// ############################################################ //
//                         Build Image                          //
// ############################################################ //

// Creates the build image for compiling and checking the operator. Returns *dagger.Container.
func (m *NetbirdProxyOperator) buildEnv() *dagger.Container {
	return dag.Container().
		From(rustImage).
		WithExec([]string{"apk", "add", "--no-cache", "musl-dev", "upx"}).
		WithExec([]string{"rustup", "component", "add", "clippy", "rustfmt"})
}

// The build image with the source mounted, and the cargo registry and build
// output cached between runs.
func (m *NetbirdProxyOperator) withSource(srcDirectory *dagger.Directory) *dagger.Container {
	return m.buildEnv().
		WithMountedDirectory("/workdir", srcDirectory).
		WithWorkdir("/workdir").
		WithMountedCache("/usr/local/cargo/registry", dag.CacheVolume("netbird-proxy-operator-cargo-registry")).
		WithMountedCache("/workdir/target", dag.CacheVolume("netbird-proxy-operator-target"))
}

// ############################################################ //
//                      Compile Binary                          //
// ############################################################ //

// Compiles the static operator binary. Returns *dagger.File.
func (m *NetbirdProxyOperator) CompileBinary(
	ctx context.Context,
	// +defaultPath="/"
	// +ignore=["target", ".git", ".dagger", "chart"]
	srcDirectory *dagger.Directory,
) *dagger.File {
	// target is a cache mount, so the binary is copied out of it, and then
	// compressed with upx.
	return m.withSource(srcDirectory).
		WithExec([]string{"cargo", "build", "--release", "--locked"}).
		WithExec([]string{"cp", "target/release/netbird-proxy-operator", "/netbird-proxy-operator"}).
		WithExec([]string{"upx", "--best", "--lzma", "/netbird-proxy-operator"}).
		File("/netbird-proxy-operator")
}

// ############################################################ //
//                     Build Runtime Image                      //
// ############################################################ //

// Compiles the binary and builds the runtime image from scratch: only the
// binary, the CA certificates the NetBird API is verified with, and a
// non-root user. Returns *dagger.Container.
func (m *NetbirdProxyOperator) BuildRuntimeImage(
	ctx context.Context,
	// +defaultPath="/"
	// +ignore=["target", ".git", ".dagger", "chart"]
	srcDirectory *dagger.Directory,
) *dagger.Container {
	fromCtr := dag.Container().
		From("alpine:latest").
		WithExec([]string{"apk", "add", "--no-cache", "ca-certificates"}).
		WithExec([]string{"adduser", "-D", "-H", "-h", "/", "-s", "/sbin/nologin", "-u", runtimeUID, "operator"})

	return dag.Container().
		WithLabel("org.opencontainers.image.source", "https://github.com/kerwood/netbird-proxy-operator").
		WithLabel("org.opencontainers.image.created", time.Now().UTC().Format(time.RFC3339)).
		WithRootfs(dag.Directory()).
		WithFile("/netbird-proxy-operator", m.CompileBinary(ctx, srcDirectory)).
		WithFile("/etc/passwd", fromCtr.File("/etc/passwd")).
		WithFile("/etc/group", fromCtr.File("/etc/group")).
		WithFile("/etc/ssl/certs/ca-certificates.crt", fromCtr.File("/etc/ssl/certs/ca-certificates.crt")).
		WithUser(runtimeUID).
		WithEntrypoint([]string{"/netbird-proxy-operator"})
}

// ############################################################ //
//                             Test                             //
// ############################################################ //

// Runs the unit tests.
func (m *NetbirdProxyOperator) Test(
	ctx context.Context,
	// +defaultPath="/"
	// +ignore=["target", ".git", ".dagger", "chart"]
	srcDirectory *dagger.Directory,
) (string, error) {
	return m.withSource(srcDirectory).
		WithExec([]string{"cargo", "test", "--locked"}).
		Stdout(ctx)
}

// ############################################################ //
//                             Lint                             //
// ############################################################ //

// Runs cargo clippy, failing on any warning.
func (m *NetbirdProxyOperator) Lint(
	ctx context.Context,
	// +defaultPath="/"
	// +ignore=["target", ".git", ".dagger", "chart"]
	srcDirectory *dagger.Directory,
) (string, error) {
	return m.withSource(srcDirectory).
		WithExec([]string{"cargo", "clippy", "--all-targets", "--locked", "--", "-D", "warnings"}).
		Stderr(ctx)
}

// ############################################################ //
//                             Fmt                              //
// ############################################################ //

// Checks the formatting with cargo fmt.
func (m *NetbirdProxyOperator) Fmt(
	ctx context.Context,
	// +defaultPath="/"
	// +ignore=["target", ".git", ".dagger", "chart"]
	srcDirectory *dagger.Directory,
) (string, error) {
	return m.buildEnv().
		WithMountedDirectory("/workdir", srcDirectory).
		WithWorkdir("/workdir").
		WithExec([]string{"cargo", "fmt", "--check"}).
		Stdout(ctx)
}

// Formats the code with cargo fmt. Returns the formatted source, to export
// over the working copy: dagger call format export --path .
func (m *NetbirdProxyOperator) Format(
	ctx context.Context,
	// +defaultPath="/"
	// +ignore=["*", "!src", "!Cargo.toml", "!rustfmt.toml"]
	srcDirectory *dagger.Directory,
) *dagger.Directory {
	return m.buildEnv().
		WithDirectory("/workdir", srcDirectory).
		WithWorkdir("/workdir").
		WithExec([]string{"cargo", "fmt"}).
		Directory("/workdir")
}

// ############################################################ //
//                             CRD                              //
// ############################################################ //

// Generates the ProxyService CRD from the Rust types. Export it to the chart
// with: dagger call crd export --path chart/crds/proxyservices.yaml
func (m *NetbirdProxyOperator) Crd(
	ctx context.Context,
	// +defaultPath="/"
	// +ignore=["target", ".git", ".dagger", "chart"]
	srcDirectory *dagger.Directory,
) *dagger.File {
	return m.withSource(srcDirectory).
		WithExec([]string{"cargo", "run", "--quiet", "--locked", "--", "crd"},
			dagger.ContainerWithExecOpts{RedirectStdout: "/proxyservices.yaml"}).
		File("/proxyservices.yaml")
}

// Checks that the CRD in the chart matches the Rust types, so a change to the
// types can't be released with an old CRD.
func (m *NetbirdProxyOperator) CheckCrd(
	ctx context.Context,
	// +defaultPath="/"
	// +ignore=["target", ".git", ".dagger"]
	srcDirectory *dagger.Directory,
) (string, error) {
	generated, err := m.Crd(ctx, srcDirectory).Contents(ctx)
	if err != nil {
		return "", err
	}
	committed, err := srcDirectory.File("chart/crds/proxyservices.yaml").Contents(ctx)
	if err != nil {
		return "", err
	}
	if generated != committed {
		return "", fmt.Errorf("chart/crds/proxyservices.yaml is out of date: run just crd")
	}
	return "The CRD in the chart is up to date.", nil
}

// ############################################################ //
//                   Check Version Conflict                     //
// ############################################################ //

// Gets the package version from Cargo.toml, checks that the chart's appVersion
// matches it, and that the tag doesn't exist in the repo. Returns the version.
func (m *NetbirdProxyOperator) CheckVersionConflict(
	ctx context.Context,
	// +defaultPath="/"
	// +ignore=["target", ".git", ".dagger"]
	srcDirectory *dagger.Directory,
	ghAuthToken *dagger.Secret,
) (string, error) {
	version, err := getCargoVersion(ctx, srcDirectory.File("Cargo.toml"))
	if err != nil {
		return "", err
	}

	// The chart runs the image tagged with its appVersion.
	appVersion, err := getChartAppVersion(ctx, srcDirectory.File("chart/Chart.yaml"))
	if err != nil {
		return "", err
	}
	if appVersion != version {
		return "", fmt.Errorf("Conflict: the chart's appVersion (%s) doesn't match the version in Cargo.toml (%s)", appVersion, version)
	}

	github, err := NewGithubClient().WithAuthToken(ctx, ghAuthToken)
	if err != nil {
		return "", err
	}
	tags, err := github.ListTags(ctx)
	if err != nil {
		return "", err
	}
	tag := "v" + version
	for _, x := range tags {
		if x == tag {
			return "", fmt.Errorf("Conflict: Git tag '%s' already exists and matches the declared version in Cargo.toml (%s)", tag, version)
		}
	}
	return version, nil
}

// ############################################################ //
//                             Release                          //
// ############################################################ //

// Checks the version, builds and pushes the image as <version> and latest, and
// creates the Github release v<version>. The image is pushed first, so a
// failed push leaves no release behind.
func (m *NetbirdProxyOperator) Release(
	ctx context.Context,
	// +defaultPath="/"
	// +ignore=["target", ".git", ".dagger"]
	srcDirectory *dagger.Directory,
	ghUser string,
	ghAuthToken *dagger.Secret,
) (string, error) {
	version, err := m.CheckVersionConflict(ctx, srcDirectory, ghAuthToken)
	if err != nil {
		return "", err
	}

	container := m.BuildRuntimeImage(ctx, srcDirectory).
		WithLabel("org.opencontainers.image.version", version).
		WithRegistryAuth("ghcr.io", ghUser, ghAuthToken)

	var published []string
	for _, tag := range []string{version, "latest"} {
		ref, err := container.Publish(ctx, imageRepo+":"+tag)
		if err != nil {
			return "", err
		}
		published = append(published, ref)
	}

	github, err := NewGithubClient().WithAuthToken(ctx, ghAuthToken)
	if err != nil {
		return "", err
	}
	release, err := github.CreateRelease(ctx, "v"+version, fmt.Sprintf("Image: `%s:%s`", imageRepo, version))
	if err != nil {
		return "", err
	}

	return fmt.Sprintf("Released %s\n%s\n%s", release.GetHTMLURL(), published[0], published[1]), nil
}
