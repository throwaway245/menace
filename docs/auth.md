# Microsoft online mode & playing on lobby servers (Hypixel & friends)

This client joins **online-mode** servers with a real Microsoft account via
the standard launcher chain.  It cannot do anything a normal player cannot:
no cheats, no protocol tricks — it is a vanilla-protocol client whose
renderer happens to be a browser window.

> Heads-up: menace speaks protocol 763 (Minecraft **1.20.1**).  Servers that
> accept 1.20.1 (Hypixel does, through its own translation layer) work; a
> server that has dropped 1.20.1 will refuse the handshake — nothing we can
> do client-side except update the protocol, which is future work.

## 1. Sign in with nothing configured (zero-config default)

Clone, build, run — that is the whole setup:

```bash
cargo build --release
./target/release/menace --online --server play.example.net:25565
```

`--online` resolves the Microsoft client id in this order (first match wins):

1. `--client-id <ID>` on the command line,
2. the `MENACE_CLIENT_ID` environment variable,
3. `~/.config/menace/config.json` containing `{"client_id": "<ID>"}`,
4. **the built-in default** — no registration step at all.

The built-in default (`menace_auth::DEFAULT_CLIENT_ID`) is **Prism
Launcher's public Entra ID client id**
`c36a9fb6-4f2a-41ff-90bd-ae7cc92031eb`, as published in Prism Launcher's
`CMakeLists.txt` (`Launcher_MSA_CLIENT_ID`).  A client id for a *public*
client is a public identifier, not a secret: it holds no credential and
grants nothing by itself.  The app is registered in the Microsoft Accounts
(consumers) tenant with public-client/device-code flow enabled, and Prism
uses it against the Minecraft API in production — so, unlike a freshly
registered app, it does not sit behind the post-May-2023 Mojang review gate
(<https://aka.ms/mce-reviewappid>) that otherwise blocks the Minecraft API
call entirely.

Two honest caveats:

- Microsoft's sign-in page names the registered app, so it may show
  **"Prism Launcher"** as the app asking for sign-in.  The CLI prints a note
  about this when the built-in id is in effect.  You still sign in as
  yourself, at Microsoft, with your own password/2FA — menace never sees
  either.
- If that app id is ever revoked or retired, the device-code request fails
  with `AADSTS700016` ("application was not found") and menace says so,
  pointing at the override below.  Nothing else changes.

Why not the *official* launcher's well-known id `00000000402b5328`?  That id
belongs to the retired Live SDK flow on `login.live.com` (authorization-code
in an embedded webview watching for the `oauth20_desktop.srf` redirect, bare
RPS ticket).  It was never an Azure AD app: the consumers device-code
endpoint answers `AADSTS700016: Application with identifier
'00000000402b5328' was not found in the directory` for it (verified
2027-01-01), so it cannot drive menace's device-code flow.  Prism's id is
the one that works on the endpoint menace already speaks.

### Bring your own app (optional override)

If you operate your own Entra ID app — or the built-in id above ever stops
working — register one (about 5 minutes, free) and pass it via any of the
first three options in the list above:

1. Open <https://portal.azure.com> → *App registrations* → *New
   registration*.
2. Name it anything.  Under *Supported account types* pick **"Personal
   Microsoft accounts only"** — `XboxLive.signin` only works with consumer
   accounts.
3. *Authentication* → *Advanced settings* → set **"Allow public client
   flows"** to **Yes** (the device-code flow is refused otherwise).  No
   redirect URI and no client secret are needed.
4. Apps created after May 2023 additionally need Mojang's approval for the
   Minecraft API (<https://aka.ms/mce-reviewappid>).  Until it is approved,
   sign-in works but the profile request returns an error.
5. Copy the *Application (client) ID*.

Refresh tokens are bound to the app that issued them: switching client ids
(e.g. built-in → your own) makes the saved session unusable, so menace
records the issuing client id in the session file and goes straight to a
fresh sign-in when it changes (older session files without one are tried
once, then fall back the same way).

## 2. Sign in (once)

```
$ menace --online --server hypixel.net
menace 0.2.0 — Minecraft Java Edition client
  server   hypixel.net
  note     using the built-in public client id (Prism Launcher's app — Microsoft's sign-in page may show that name); pass --client-id / MENACE_CLIENT_ID to use your own approved app
Microsoft login — sign in in your browser:
  1. open https://www.microsoft.com/link
  2. enter the code: ABCD3-EFGH9
  3. wait for this terminal (expires in 900s)
```

Open the URL on any device, enter the code, sign in with the Microsoft
account that owns your Minecraft profile.  menace then walks Xbox Live →
XSTS → Minecraft → profile, **saves the session** to
`~/.cache/menace/session.json` (mode 0600), and joins the server.

From now on, runs renew the session silently with the saved refresh token —
no browser, no code.  The file can be moved/removed; `--fresh-signin` forces
a new browser sign-in, `--logout` deletes the saved session.

## 3. Join a minigame

Open the printed `http://localhost:8080/` in a browser and click *Play*.
Everything below works from the browser:

- **Type a command** — press `T` and type e.g.
  `/play arcade_dropper` (Hypixel's `/play` family works for Arcade games),
  `/lobby` to return to a lobby, or whatever the server documents.
- **Use the game menu** — Hypixel's compass opens the game menu:
  1. select the compass slot (`5` on the hotbar or click the slot),
  2. press `H` ("use held item" — a right-click in the air),
  3. the menu appears as a container panel; **click the minigame you want**,
     which sends a real container click.  Regular chests work the same way.

From a terminal instead: `menace --online --server hypixel.net --join "play
arcade_dropper"` runs the command five seconds after joining (see
`--join-delay`).

## 4. How the pieces fit

| piece | crate | notes |
|---|---|---|
| device-code flow | `menace-auth` | `authenticate` / `ensure_account` / `refresh`; built-in `DEFAULT_CLIENT_ID` |
| session storage | `menace-auth` | `save_session` / `load_session` / `logout` (0600); records the issuing client id |
| session join | `menace-auth` | `session_join` posts the server hash before encryption |
| RSA PKCS#1 v1.5 + AES-CFB8 | `menace-protocol::crypt` | `#![forbid(unsafe_code)]`, pure-Rust crates |
| login state machine | `menace-bot` | encryption request/response, compression, login success |
| container clicks | `menace-bot` | `click_container`, window state, events |
| browser UI | `web/app.js` | chat (`T`), container panel, `H` = use item |

Tests that do **not** need an account:

- `tools/e2e/fake_mc_server.py` + `tools/e2e/online_login_check.py` — a
  Python `cryptography` implementation of the server side of the login
  (RSA-2048 decrypt of the shared secret + verify token, AES-CFB8 in both
  directions) run against the real `menace` binary.
- Unit tests: the server-hash known vectors, session-store round trip,
  token/refresh body shapes, client-id resolution precedence.
- The built-in default was verified against the live Microsoft endpoint:
  the device-code request returns HTTP 200 with a user code, and polling
  the token endpoint answers `authorization_pending` — i.e. the flow waits
  for the account holder, exactly as designed.  (Completing the sign-in
  itself requires the account holder's browser; that step is Microsoft's
  page, not menace code.)

## 5. Troubleshooting

| symptom | meaning |
|---|---|
| "device code request failed … AADSTS700016" | the client id isn't in the Microsoft Accounts tenant: the built-in id was revoked, a legacy Live SDK id (e.g. `00000000402b5328`) was passed on the Azure endpoint, or your own id is mistyped/absent — drop the override to use the built-in, or fix/pass your own approved app |
| "device code request failed … AADSTS700038" | the client id is not a valid application identifier at all — check for stray whitespace/a pasted label |
| "refresh failed (HTTP 400): invalid_grant" | the saved session expired or was revoked — `menace --fresh-signin` |
| signed in again after changing `--client-id` | expected: refresh tokens belong to the app that issued them; menace detects the change from the session file and re-signs-in once |
| "sign-in did not return a refresh token" | the app registration refuses the `XboxLive.offline_access` scope (menace requests it by default; re-check step 1 of the override) |
| XSTS error 2148916233 | the Xbox account has no Minecraft profile yet — launch official Minecraft once |
| XSTS error 2148916227 | the account is banned from Xbox Live |
| "Minecraft profile request failed (404)" | this Microsoft account owns no Minecraft licence |
| profile/approval errors with your own app | the Azure app needs Mojang's Minecraft API approval (<https://aka.ms/mce-reviewappid>) |
| kicked on join | check the account isn't banned on that server; 2FA on the Microsoft account is fine |
