# CI notes

## Why checkout is manual

This repository was created with Git's **SHA-256 object format**. GitHub Actions'
`actions/checkout` initialises its working repo with `git init` (which defaults
to **SHA-1**) and then fetches the build commit by id. Because the commit id is a
SHA-256 hash, the SHA-1 working repo can't resolve it and checkout fails with:

```
couldn't find remote ref <sha256-commit-id>
... git ... failed with exit code 128
```

So each job checks out manually with a SHA-256-initialised repo:

```sh
git init -q --object-format=sha256 .
git remote add origin "https://x-access-token:${GH_TOKEN}@github.com/${GITHUB_REPOSITORY}.git"
git -c protocol.version=2 fetch --depth 1 origin "${GITHUB_SHA}"
git checkout -q --detach FETCH_HEAD
```

`GH_TOKEN` is the job's `github.token` (auto-masked in logs). Fetching the commit
by id works because GitHub allows fetching a reachable commit.

## The alternative: a SHA-1 repository

SHA-256 repos are still experimental across the GitHub ecosystem (Actions, some
API and UI features, third-party tooling), so expect similar friction elsewhere.
If you'd rather have fully standard tooling, recreate the repo with the default
SHA-1 format and re-push — then `actions/checkout@v4` works normally and this
manual step can be deleted. That is a deliberate, one-way choice; the manual
checkout above lets you keep SHA-256 in the meantime.
