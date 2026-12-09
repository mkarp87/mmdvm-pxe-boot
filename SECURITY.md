# Security policy

## Supported versions

Only the latest 1.x release is supported.

## Reporting a vulnerability

Please do not open a public issue for a security problem. Use GitHub's
private reporting instead: **Security → Report a vulnerability** on this
repository. Include what you found, how to reproduce it and the version
(shown in the admin UI footer).

You can expect an answer within a few days. Fixes are released as a new 1.x
version and noted in [CHANGELOG.md](CHANGELOG.md).

## Hardening notes

See "Security notes" in the [README](README.md): set a strong admin
password, put the admin UI behind HTTPS, and keep the boot server off the
open internet unless you use the enrollment and HTTPS options described there.
