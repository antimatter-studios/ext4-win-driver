# features.d

A pull request that adds, fixes, refuses or removes behaviour adds one file
here, named for its branch: `feat/luks2-readonly` writes
`feat-luks2-readonly.md`. A release applies every fragment to
[`docs/features.md`](../docs/features.md) with
`../rust-fs-core/scripts/features-gather.sh VERSION` and deletes the
fragments, so this directory holds only what the next release will say
(agent-core v11, "Keep the features page current").

A fragment is one or more `## Section` headings the page already has, each
over rows in that section's columns. A row whose first cell, the Feature,
matches an existing row replaces it where it stands; a new one is appended
to the section. `remove: KEY` deletes the row whose Feature is exactly
`KEY`, and `rename: KEY` followed by a row replaces that row under the new
row's own key.

`Since` is `Unreleased (#N)` until the release turns every `Unreleased`
into the version. `chore lint` runs `features-check.sh`, which holds every
fragment to the page and refuses a page that still holds an `Unreleased` row.
