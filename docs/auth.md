# Microsoft online mode & playing on lobby servers (Hypixel & friends)

This client joins **online-mode** servers with a real Microsoft account via
the standard launcher chain.  It cannot do anything a normal player cannot:
no cheats, no protocol tricks — it is a vanilla-protocol client whose
renderer happens to be a browser window.

> Heads-up: menace speaks protocol 763 (Minecraft **1.20.1**).  Servers that
> accept 1.20.1 (Hypixel does, through its own translation layer) work; a
> server that has dropped 1.20.1 will refuse the handshake — nothing we can
> do client-side except update the protocol, which is future work.

## 1. No setup needed

menace ships with a built-in OAuth client ID (from Prism Launcher), so you
don't need to register your own Azure app.  Just run:

```
$ menace --online --server hypixel.net
```

If the built-in client ID ever stops working (or you prefer to use your own),
you can override it with any of these (first match wins):

- `menace --online --client-id <ID>`
- the `MENACE_CLIENT_ID` environment variable
- `~/.config/menace/config.json` containing `{"client_id": "<ID>"}`

### Custom app registration (optional, about 5 minutes)

If you want to use your own Entra ID (Azure AD) app registration:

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
5. Copy the *Application (client) ID* and pass it with `--client-id <ID>`.

## 2. Sign in (once)

```
$ menace --online --server hypixel.net
menace 0.2.0 — Minecraft Java Edition client
  server   hypixel.net
Microsoft login — sign in in your browser:
  1. open https://microsoft.com/devicelogin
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
| device-code flow | `menace-auth` | `authenticate` / `ensure_account` / `refresh` |
| session storage | `menace-auth` | `save_session` / `load_session` / `logout` (0600) |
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
  token/refresh body shapes.

## 5. Troubleshooting

| symptom | meaning |
|---|---|
| "refresh failed (HTTP 400): invalid_grant" | the saved session expired or was revoked — `menace --fresh-signin` |
| "sign-in did not return a refresh token" | the app registration lacks `offline_access` (it is requested by default; re-check step 1) |
| XSTS error 2148916233 | the Xbox account has no Minecraft profile yet — launch official Minecraft once |
| XSTS error 2148916227 | the account is banned from Xbox Live |
| "Minecraft profile request failed (404)" | this Microsoft account owns no Minecraft licence |
| profile/approval errors | the Azure app needs Mojang's Minecraft API approval (<https://aka.ms/mce-reviewappid>) |
| kicked on join | check the account isn't banned on that server; 2FA on the Microsoft account is fine |
