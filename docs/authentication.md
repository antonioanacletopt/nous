# Authentication

How Nous gets the credentials of the external accounts it uses. No
secret ever goes into `config.toml` or into git: the config only names
an environment variable or a file under `%LOCALAPPDATA%\Nous\tokens`.

## GitHub Copilot (license account)

The Copilot provider (`kind = "copilot"`, see `providers.md`) answers
with the plan of the GitHub account whose token it uses. The license is
on a company-managed account (`antonio-anacleto-ext_SAGCP`, an
Enterprise Managed User: sign-in goes through the Siemens SSO). The
personal account (`antonioanacletopt`) stays the active `gh` account
for everything else.

The license account's token lives in its own user environment variable,
`NOUS_COPILOT_TOKEN`, and the provider points to it:

```toml
[[provider]]
name = "copilot"
kind = "copilot"
api_key_env = "NOUS_COPILOT_TOKEN"
```

### Getting the token

Use a separate `gh` configuration folder so the personal login is not
touched. In a PowerShell window of your own (the login opens the
browser):

```powershell
$env:GH_CONFIG_DIR = "$env:LOCALAPPDATA\Nous\gh-copilot"
gh auth login --hostname github.com --web
```

1. `gh` prints a one-time code and the address
   `https://github.com/login/device`.
2. Open that address in a private (InPrivate) browser window, so the
   personal account's session does not get in the way, and type the
   code.
3. Sign in as `antonio-anacleto-ext_SAGCP` (Siemens login) and approve
   GitHub CLI.

Then, in the same window (`GH_CONFIG_DIR` must still be set):

```powershell
gh auth status
[Environment]::SetEnvironmentVariable("NOUS_COPILOT_TOKEN", (gh auth token), "User")
Remove-Item Env:GH_CONFIG_DIR
gh auth status
```

The first `gh auth status` shows the license account; the second, after
clearing the variable, shows the personal account again.

If the sign-in goes to a `*.ghe.com` address instead of `github.com`,
or the company policy blocks the GitHub CLI approval, the commands above
do not apply as they are.

### Making the daemon see it

A process only sees environment variables that existed when it
started. After setting or changing `NOUS_COPILOT_TOKEN`, restart the
daemon: the autostart (`nous-daemon.bat`, started by Windows at logon)
picks it up, and the deploy script reads the user variables from the
registry before starting the daemon. When the variable is missing, the
daemon logs `provider 'copilot' skipped: environment variable ... not
set` and the other providers keep working.

### Checking

- `GET /v1/models` lists `copilot/<id>` for the account's models (28 on
  2026-12-13, among them `claude-sonnet-5.5`, `gpt-6-luna`,
  `gemini-4-neon`).
- `data/provider_usage.json` records, per response, the quota GitHub
  reports: on the license plan `chat` is unlimited and `premium` shows
  the percentage left and the reset date.

### Renewing or revoking

The token is an OAuth token of the GitHub CLI (`gho_...`). It stops
working if it is revoked or the company's SSO invalidates it; Copilot
then answers with an authentication error and the router's fallback
answers instead. To renew, repeat "Getting the token" and restart the
daemon. To revoke, open GitHub (license account) > Settings >
Applications > Authorized OAuth Apps > GitHub CLI, and delete the
variable:

```powershell
[Environment]::SetEnvironmentVariable("NOUS_COPILOT_TOKEN", $null, "User")
```
