# Security

OpenDive controls the mouse and keyboard and holds API keys, so a safety problem in it matters.

## Reporting a problem

Report it in private. On the repository's **Security** tab press **Report a vulnerability**:
<https://github.com/genclass-dev/OpenDive/security/advisories/new>. Please do not open a
public issue for it.

Say what you did, what happened and what you expected. The steps to make it happen again, the
OpenDive version (`opendive --version`) and the operating system help most. Leave keys and
private screen content out of the report.

## What counts

- Anything that lets a web page, a document or a model reply make OpenDive act past its safety
  checks: a risky step with no pause, typing into a password field, an action after you pressed
  stop, an action while your own input should have paused it.
- Anything that leaks an API key: into a log, an error message, the settings file, the text
  sent to a model, or a request to any address other than the service the key is for.
- An update that installs something other than a release of this project.

A model doing a harmless task badly is a bug, not a security problem. Open an ordinary issue
for it.

## No bounty

There is no bounty for reports.
