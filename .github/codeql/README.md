# CodeQL configuration

`codeql-config.yml` lists vendor/third-party paths to exclude from analysis.

## This config is inert today

The repo runs CodeQL **Default Setup**. Default Setup does not pick this file
up on its own — it uses the languages and query suite chosen in **Settings →
Code security → CodeQL analysis** — so nothing in `codeql-config.yml`
currently affects a scan.

The `github-codeql-config-file` repository property would make Default Setup
read it, but repository properties are an organization feature: this repo is
owned by a personal account and the properties API returns 404 for it. The
file therefore only takes effect under Advanced Setup.

The step that used to be documented here — "edit and re-save Default Setup so
it picks up the config" — does not work. Do not re-add it.

## Path filters cannot exclude inline test modules

Even under Advanced Setup, `paths-ignore` only removes whole files. Most of
this repo's test code lives in `#[cfg(test)] mod tests` blocks *inside*
production `.rs` files, so a path filter can never reach it. Queries such as
`rust/hard-coded-cryptographic-value` and `rust/cleartext-logging` fire on
those fixtures.

Those alerts are handled per-alert in the Security tab, dismissed as **used in
tests**. That keeps the query live for production code, which is the point —
a path filter or a query filter would blind it everywhere.

## Switching to Advanced Setup

`.github/workflows/codeql.yml_bak` is a ready workflow that passes
`config-file: ./.github/codeql/codeql-config.yml` to the init action. To use
it, rename it to `codeql.yml` **and disable Default Setup in the GitHub UI
first**. The order matters, and not because of double scanning: while Default
Setup is enabled it disables CodeQL workflows and blocks their analysis
uploads, so the renamed workflow would run and then fail to publish results.

The C/C++ job needs this since `cross-compile/anyka-sdk/third_party/vo-aacenc`
was added: it went from about 2 minutes to hanging in the analysis step.

Otherwise, worth doing only if vendor-path noise (e.g. `cross-compile/anyka_reference/**`)
comes back in volume; one-off vendor alerts are cheaper to dismiss.
