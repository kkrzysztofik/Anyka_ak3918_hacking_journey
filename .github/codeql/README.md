# CodeQL configuration

`codeql-config.yml` lists vendor/third-party paths to exclude from analysis.

## Advanced Setup, and why

`.github/workflows/codeql.yml` passes this file to CodeQL. The repo switched
from Default Setup because that ignores the file, and the C/C++ job went from
about 2 minutes to hanging once `cross-compile/anyka-sdk/third_party/vo-aacenc`
was added.

Keep Default Setup **disabled** in Settings → Code security. While it is on, it
blocks this workflow's uploads.

The `github-codeql-config-file` repository property is not an alternative:
repository properties are an organization feature, and this repo is owned by a
personal account.

## Path filters cannot exclude inline test modules

`paths-ignore` only removes whole files. Most of
this repo's test code lives in `#[cfg(test)] mod tests` blocks *inside*
production `.rs` files, so a path filter can never reach it. Queries such as
`rust/hard-coded-cryptographic-value` and `rust/cleartext-logging` fire on
those fixtures.

Those alerts are handled per-alert in the Security tab, dismissed as **used in
tests**. That keeps the query live for production code, which is the point —
a path filter or a query filter would blind it everywhere.
