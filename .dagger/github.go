package main

import (
	"context"
	"dagger/netbird-proxy-operator/internal/dagger"
	"fmt"
	"strings"

	"github.com/google/go-github/v74/github"
)

type Github struct {
	client *github.Client
	repo   string
	owner  string
}

// ############################################################ //
//                      New Github Client                       //
// ############################################################ //

// Creates a new Github client with no authentication.
//
// Returns *Github struct.
func NewGithubClient() *Github {
	return &Github{
		client: github.NewClient(nil),
		owner:  "kerwood",
		repo:   "netbird-proxy-operator",
	}
}

// ############################################################ //
//            Implemented Function: With Auth Token             //
// ############################################################ //

// Adds a *dagger.Secret as authentication to the Github client.
//
// Returns the Github struct. (*Github struct, error)
func (g *Github) WithAuthToken(ctx context.Context, token *dagger.Secret) (*Github, error) {
	plainTextToken, err := token.Plaintext(ctx)
	if err != nil {
		return nil, err
	}
	g.client = g.client.WithAuthToken(strings.TrimSpace(plainTextToken))
	return g, nil
}

// ############################################################ //
//               Implemented Function: List Tags                //
// ############################################################ //

// List all tags in the repository.
//
// Returns a string slice with all tags. ([]string, error)
func (g *Github) ListTags(ctx context.Context) ([]string, error) {
	var allTags []string
	opts := &github.ListOptions{PerPage: 100}
	for {
		tags, resp, err := g.client.Repositories.ListTags(ctx, g.owner, g.repo, opts)
		if err != nil {
			return nil, fmt.Errorf("failed to list tags: %v", err)
		}
		for _, tag := range tags {
			allTags = append(allTags, tag.GetName())
		}
		if resp.NextPage == 0 {
			break
		}
		opts.Page = resp.NextPage
	}
	return allTags, nil
}

// ############################################################ //
//             Implemented Function: Create Release             //
// ############################################################ //

// Creates a Github release, and with it the tag.
//
// Returns the RepositoryRelease struct. (*github.RepositoryRelease, error)
func (g *Github) CreateRelease(ctx context.Context, tag, body string) (*github.RepositoryRelease, error) {
	releaseDraft := &github.RepositoryRelease{
		TagName:              github.Ptr(tag),
		TargetCommitish:      github.Ptr("main"),
		Name:                 github.Ptr(g.repo + "-" + tag),
		Body:                 github.Ptr(body),
		Draft:                github.Ptr(false),
		Prerelease:           github.Ptr(false),
		MakeLatest:           github.Ptr("true"),
		GenerateReleaseNotes: github.Ptr(true),
	}

	release, resp, err := g.client.Repositories.CreateRelease(ctx, g.owner, g.repo, releaseDraft)
	if err != nil {
		return nil, fmt.Errorf("failed to create release: %v. Github response: %v", err, resp)
	}
	return release, nil
}
