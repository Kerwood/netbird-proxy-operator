# Everything runs in Dagger, the same as in the Github workflows. Run
# "dagger functions" to see them all.

image := "ghcr.io/kerwood/netbird-proxy-operator:dev"

[private]
default:
	@just --list

# Run the tests, clippy, the format check and the CRD check
check: test lint fmt check-crd

# Run the unit tests
test:
    dagger call test

# Run clippy, failing on any warning
lint:
    dagger call lint

# Check the formatting
fmt:
    dagger call fmt

# Format the code
format:
    dagger call format export --path .

# Regenerate the CRD in the chart from the Rust types
crd:
    dagger call crd export --path chart/crds/proxyservices.yaml

# Check that the CRD in the chart matches the Rust types
check-crd:
    dagger call check-crd

# Build the runtime image and load it into podman as the dev image
image:
    dagger call build-runtime-image export --path target/image.tar
    podman tag $(podman load -q -i target/image.tar | sed 's/^Loaded image: //') {{image}}

# Run the image against $KUBECONFIG (needs NETBIRD_MANAGEMENT_URL, NETBIRD_API_KEY, CLUSTER_NAME)
run: image
    podman run --rm --network host -v $KUBECONFIG:/kubeconfig:ro,z -e KUBECONFIG=/kubeconfig \
        -e NETBIRD_MANAGEMENT_URL -e NETBIRD_API_KEY -e CLUSTER_NAME -e RUST_LOG {{image}}
