package main

import (
	"context"
	"dagger/netbird-proxy-operator/internal/dagger"
	"fmt"
	"regexp"
	"strings"

	"github.com/pelletier/go-toml"
)

// Reads the Cargo.toml file and returns the 'version' property as string
func getCargoVersion(ctx context.Context, cargoFile *dagger.File) (string, error) {
	content, err := cargoFile.Contents(ctx)
	if err != nil {
		return "", fmt.Errorf("failed to read Cargo.toml: %w", err)
	}

	tree, err := toml.Load(content)
	if err != nil {
		return "", fmt.Errorf("failed to parse TOML: %w", err)
	}

	version := tree.Get("package.version")
	if version == nil {
		return "", fmt.Errorf("version not found in Cargo.toml")
	}

	return fmt.Sprintf("%v", version), nil
}

var appVersionRe = regexp.MustCompile(`(?m)^appVersion:\s*(.+)$`)

// Reads the chart's Chart.yaml and returns its 'appVersion', without quotes.
func getChartAppVersion(ctx context.Context, chartFile *dagger.File) (string, error) {
	content, err := chartFile.Contents(ctx)
	if err != nil {
		return "", fmt.Errorf("failed to read Chart.yaml: %w", err)
	}
	match := appVersionRe.FindStringSubmatch(content)
	if match == nil {
		return "", fmt.Errorf("appVersion not found in Chart.yaml")
	}
	return strings.Trim(strings.TrimSpace(match[1]), `"'`), nil
}
