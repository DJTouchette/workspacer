# Notes for the next release

One file per change, so two open pull requests never conflict over
`CHANGELOG.md`. Name it `<change>.<kind>.md`, where the kind is `added`,
`changed`, `improved`, `fixed`, `removed` or `security`:

```
changelog.d/terminal-keeps-focus.fixed.md
```

Write what you would have written under that heading, starting with `- `:

```
- Keyboard shortcuts in the native app keep working after a click removes the
  button that was clicked.
```

The nightly's release page shows these notes. When a release is cut,
`node scripts/changelog-section.mjs --fold` moves them into `CHANGELOG.md` and
deletes the files.
