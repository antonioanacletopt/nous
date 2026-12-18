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

Use a separate `gh` configuration folder, and keep the token out of the
Windows credential store. In a PowerShell window of your own (the
login opens the browser):

```powershell
$env:GH_CONFIG_DIR = "$env:LOCALAPPDATA\Nous\gh-copilot"
gh auth login --hostname github.com --web --insecure-storage
```

`--insecure-storage` is essential. Every `gh` configuration folder
shares the same Windows credential store entry for the active account
of `github.com`. Without it, this login overwrites the personal
account's token: `gh auth status` keeps showing the personal account,
but `gh` and git act as the license account ("Repository not found" on
the personal repositories). That happened on 2026-12-13; the repair is
at the end of this section.

1. `gh` prints a one-time code and the address
   `https://github.com/login/device`.
2. Open that address in a private (InPrivate) browser window, so the
   personal account's session does not get in the way, and type the
   code.
3. Sign in as `antonio-anacleto-ext_SAGCP` (Siemens login) and approve
   GitHub CLI. Answer "No" to "Authenticate Git with your GitHub
   credentials".

Then, in the same window (`GH_CONFIG_DIR` must still be set):

```powershell
gh auth status
[Environment]::SetEnvironmentVariable("NOUS_COPILOT_TOKEN", (gh auth token), "User")
Remove-Item Env:GH_CONFIG_DIR
Remove-Item -Recurse "$env:LOCALAPPDATA\Nous\gh-copilot"
gh api user --jq .login
```

The first `gh auth status` shows the license account. The folder is no
longer needed once the token is in the variable. The last command must
print the personal account (`antonioanacletopt`); `gh auth status` is
not enough, because it reads the account name from the configuration,
not from the token.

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

### Repair: gh acting as the wrong account

If `gh api user --jq .login` prints the license account, put the
personal token back in the active entry (the per-account entry still
has it) and let git use `gh` for github.com:

```powershell
gh auth token --user antonioanacletopt | gh auth login --hostname github.com --with-token
gh auth setup-git --hostname github.com
gh api user --jq .login
```

## Google Workspace (tasks, gmail, calendar, drive)

The four Google MCP servers share one OAuth client (a "Desktop" client
of **the user's own** Google Cloud project) and one refresh token. The
config only names the files under the tokens dir (`%LOCALAPPDATA%\Nous\tokens`
on Windows; `~/.local/share/nous/tokens` on the rest): `client_id`,
`client_secret_file` (`google.client_secret`), `refresh_file`
(`google.refresh`, shared) and one `token_file` per server (the current
access token). The daemon renews the access token on its own; the
browser login is only needed to get a refresh token.

**The install does not do this** (it is the user's Google account, a
one-time OAuth). The user creates the project + the client + publishes
the app + logs in — and **can ask the Nous for the exact steps** (the
Nous knows this doc and the user's config, and guides it command by
command, with the user's own project id, domain and account — never
the ones of the repository). The steps below are the generic ones; the
project id / domain / account are the user's.

### The 7-day trap

While the project's OAuth consent screen is in "Testing" status, Google
expires every refresh token after 7 days. The daemon then logs
`invalid_grant` ("Token has been expired or revoked") and the four
servers go down. That happened on 2026-12-12, exactly 7 days after the
first login. The fix is to publish the app once. Google only lets an app be
published with a complete branding page, which needs three public
links; the daemon serves them (files in `data/public/`, defaults in
the repository's `public/`, served without the token through the
tunnel):

1. Open https://console.cloud.google.com/auth/branding?project=562401748273
   and fill in:
   - App name: `Nous`
   - User support email and developer contact: the Gmail address
   - Application home page: `https://nous.nexusforbusiness.com/public/home`
   - Application privacy policy link: `https://nous.nexusforbusiness.com/public/privacy`
   - Application terms of service link: `https://nous.nexusforbusiness.com/public/terms`
   - Authorized domains: `nexusforbusiness.com`
   - No logo: a logo makes Google require a brand verification.
2. Open https://console.cloud.google.com/auth/audience?project=562401748273,
   click "Publish app" and confirm. The status becomes "In production".

The domain is on Cloudflare: if Google asks to prove ownership of
`nexusforbusiness.com` (Google Search Console), the proof is a TXT
record added in the Cloudflare DNS of the domain.

There is no review to wait for: an app for personal use can stay
unverified. The only effect is that the consent page shows "Google
hasn't verified this app"; choose "Advanced" and continue.

### Logging in

After publishing (a refresh token issued while still in Testing keeps
the 7-day limit), run from the repository:

```powershell
python scripts\google_login.py --account antonio.anacleto@gmail.com
```

The browser opens on Google's consent page; allow every permission.
The script uses PKCE and a loopback redirect (`127.0.0.1:8099`), writes
the refresh token and the first access token atomically, and prints the
account that authorized and any permission left unticked. Then restart
the daemon so the servers reconnect.

### When it happens again

A refresh token also dies if the account's password changes, if access
is removed in https://myaccount.google.com/permissions, or after six
months without use. The symptom is the same `invalid_grant`; the cure
is "Logging in" again.
