# Reporting a security issue

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Use [GitHub's private reporting form](https://github.com/binadit/RustSearch/security/advisories/new)
for suspected vulnerabilities. Sign in to GitHub and check that the target
repository is `binadit/RustSearch`. Keep reports and follow-up details in
the private advisory. Please keep sensitive reports out of public issues,
pull requests and benchmark logs.

## What to include

- The exact commit or release tag, output of `rustsearch --version`, OS,
  architecture and installation method. Multiple main builds share a version.
- What you expected, what happened, and the affected operation and access
  level. Describe the impact without including any customer information.
- Minimal steps using synthetic inputs in an isolated environment you own.
  Remove tokens, passwords, private keys, internal addresses, real document
  contents, queries, backups and identifiers. Never send a live data directory.

If you accidentally exposed credentials, revoke them at their issuer.
Redact the values from the report. If the private form is inaccessible,
a public issue may request a private contact route without describing
the vulnerability.

## Scope and maintenance

Identify whether the issue affects a published artifact, a source checkout
or both. The tagged prerelease and the development branch have different
features. No long-term support schedule or response deadline is promised.
Use [the installation guide](docs/installation.md) to verify provenance and
test upgrades on separate data. Keep test instances on loopback. A passing
test suite does not establish safety for internet exposure.

For maintainers, reproduce privately with a synthetic fixture. Record affected
revisions, check both release and development behavior, test the fix and
document any upgrade or recovery steps. Coordinate disclosure via the private
advisory. Keep sensitive reproduction details out of public changes.
