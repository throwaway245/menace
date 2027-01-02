//! Microsoft Account (consumer) authentication for Java Edition online mode.
//!
//! This wires up the full launcher chain — device code flow, Xbox Live, XSTS,
//! Minecraft login and profile retrieval — plus the session server join the
//! client must make after the Encryption Request. Nothing here is written to
//! disk: the caller owns the tokens and decides what to do with them.
//!
//! Protocol chain (docs/protocol.md § Online mode):
//!
//! 1. Device code flow — POST `login.microsoftonline.com/.../devicecode`,
//!    user signs in at the printed URL, CLI polls `.../token` for the result.
//!    This is the flow recommended for a CLI: no redirect URI, no local HTTP
//!    listener, no extra app surface.
//! 2. Xbox Live — POST `user.auth.xboxlive.com/user/authenticate`
//! 3. XSTS — POST `xsts.auth.xboxlive.com/xsts/authorize` (RETAIL)
//! 4. Minecraft access token — POST `api.minecraftservices.com/authentication/login_with_xbox`
//! 5. Minecraft profile — GET `api.minecraftservices.com/minecraft/profile`
//! 6. Session join — POST `sessionserver.mojang.com/session/minecraft/join`
//!
//! Note: consumer Microsoft accounts only (the consumers tenant). This cannot
//! be used for work/school accounts. Apps created after May 2023 must be
//! approved for Minecraft access via https://aka.ms/mce-reviewappid before the
//! Minecraft API will work — which is why this crate ships a built-in default
//! ([`DEFAULT_CLIENT_ID`], Prism Launcher's public client id) so a fresh clone
//! can sign in with no app registration at all. Passing your own approved app
//! id instead still works everywhere a client id is accepted.
//!
//! # Example
//!
//! ```no_run
//! let account = menace_auth::authenticate(
//!     menace_auth::DEFAULT_CLIENT_ID,
//!     |dc| println!("open {} and enter {}", dc.verification_uri, dc.user_code),
//!     || {},
//! );
//! // `account` is a fully resolved Account (access token, uuid, username)
//! ```

#![forbid(unsafe_code)]

use menace_json::Json;
use std::fmt;
use std::time::Duration;

// ---------------------------------------------------------------------------
// endpoints
// ---------------------------------------------------------------------------

pub const DEVICE_CODE_URL: &str = "https://login.microsoftonline.com/consumers/oauth2/v2.0/devicecode";
pub const TOKEN_URL: &str = "https://login.microsoftonline.com/consumers/oauth2/v2.0/token";
pub const XBOX_AUTH_URL: &str = "https://user.auth.xboxlive.com/user/authenticate";
pub const XSTS_URL: &str = "https://xsts.auth.xboxlive.com/xsts/authorize";
pub const MC_LOGIN_URL: &str = "https://api.minecraftservices.com/authentication/login_with_xbox";
pub const MC_PROFILE_URL: &str = "https://api.minecraftservices.com/minecraft/profile";
pub const SESSION_JOIN_URL: &str = "https://sessionserver.mojang.com/session/minecraft/join";

/// Built-in Entra ID (Azure AD) application id used when the user has not
/// configured their own — this is what makes `--online` zero-config after a
/// plain `git clone` + `cargo build`: no portal visit, no app registration.
///
/// This is **Prism Launcher's public client id**
/// (`c36a9fb6-4f2a-41ff-90bd-ae7cc92031eb`, published in Prism Launcher's
/// `CMakeLists.txt` as `Launcher_MSA_CLIENT_ID`). A client id for a public
/// client is a public identifier, not a secret: it carries no credential and
/// grants nothing by itself — the user still signs in as themselves at
/// Microsoft, with 2FA/recovery exactly as usual. The app is registered in
/// the Microsoft Accounts (consumers) tenant with public-client/device-code
/// flow enabled, and Prism uses it against the Minecraft API in production,
/// so it is not subject to the post-May-2023 Mojang app-review gate that
/// blocks freshly registered apps. Verified live against
/// `login.microsoftonline.com/consumers/oauth2/v2.0/devicecode`: it returns
/// a device code and the token endpoint answers `authorization_pending`
/// (see `docs/auth.md`).
///
/// Do **not** swap in the legacy official-launcher id `00000000402b5328`:
/// that id belongs to the retired Live SDK flow on `login.live.com`
/// (authorization-code via a desktop redirect, bare RPS ticket) and is not
/// found in the Azure AD consumers directory — this endpoint answers
/// `AADSTS700016: Application with identifier '00000000402b5328' was not
/// found` for it (verified 2027-01-01).
///
/// Caveats: Microsoft's sign-in page names the registered app (Prism
/// Launcher), and if that app id is ever revoked/retired the device-code
/// request fails with `AADSTS700016` — the CLI then points at the
/// `--client-id` / `MENACE_CLIENT_ID` override for your own approved app.
pub const DEFAULT_CLIENT_ID: &str = "c36a9fb6-4f2a-41ff-90bd-ae7cc92031eb";

/// The scopes requested from Microsoft, verbatim as Prism Launcher's
/// device-code step sends them for [`DEFAULT_CLIENT_ID`]:
/// `XboxLive.SignIn` yields the access token Xbox Live consumes as an RPS
/// ticket, and `XboxLive.offline_access` makes Microsoft also issue the
/// refresh token that [`ensure_account`] persists for silent renewal.
/// (Requesting only `XboxLive.signin`, as this crate used to, yields no
/// refresh token for a first sign-in, so the saved session could never be
/// created — `ensure_account` then failed right after a successful login.)
pub const MINECRAFT_SCOPE: &str = "XboxLive.SignIn XboxLive.offline_access";

const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// Default poll interval for the device-code token endpoint, per the one
/// returned by the device-code response (the server default is 5s).
const DEFAULT_POLL_INTERVAL: u64 = 5;
/// Safety net so a misbehaving server cannot keep us polling forever.
const MAX_POLL_SECONDS: u64 = 900;

// ---------------------------------------------------------------------------
// errors
// ---------------------------------------------------------------------------

/// Anything that can go wrong anywhere in the auth chain. One message type,
/// friendly, with the endpoint and the server's own error text.
#[derive(Debug)]
pub struct AuthError(pub String);

impl AuthError {
    fn new(message: impl Into<String>) -> AuthError {
        AuthError(message.into())
    }
}

impl fmt::Display for AuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for AuthError {}

impl From<ureq::Error> for AuthError {
    fn from(e: ureq::Error) -> AuthError {
        AuthError::new(format!("network error: {e}"))
    }
}

impl From<menace_json::JsonError> for AuthError {
    fn from(e: menace_json::JsonError) -> AuthError {
        AuthError::new(format!("could not parse server response: {e}"))
    }
}

pub type Result<T> = std::result::Result<T, AuthError>;

// ---------------------------------------------------------------------------
// HTTP plumbing
// ---------------------------------------------------------------------------

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(CONNECT_TIMEOUT))
        .http_status_as_error(false) // we inspect status codes ourselves
        .user_agent("menace-online-mode")
        .build()
        .into()
}

/// `application/x-www-form-urlencoded` body builder with proper percent-encoding.
fn form_encode(pairs: &[(&str, &str)]) -> String {
    fn encode_component(s: &str) -> String {
        let mut out = String::new();
        for b in s.as_bytes() {
            match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                    out.push(*b as char)
                }
                _ => out.push_str(&format!("%{b:02X}")),
            }
        }
        out
    }
    pairs
        .iter()
        .map(|(k, v)| format!("{}={}", encode_component(k), encode_component(v)))
        .collect::<Vec<_>>()
        .join("&")
}

fn post_json(url: &str, body: &str, accept: &str) -> Result<(u16, String)> {
    let agent = agent();
    let mut response = agent
        .post(url)
        .header("Content-Type", "application/json")
        .header("Accept", accept)
        .send(body)
        .map_err(AuthError::from)?;
    let status: u16 = response.status().into();
    let text = response
        .body_mut()
        .read_to_string()
        .unwrap_or_else(|_| format!("<could not read body: status {status}>"));
    Ok((status, text))
}

fn post_form(url: &str, body: &str) -> Result<(u16, String)> {
    let agent = agent();
    let mut response = agent
        .post(url)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .header("Accept", "application/json")
        .send(body)
        .map_err(AuthError::from)?;
    let status: u16 = response.status().into();
    let text = response
        .body_mut()
        .read_to_string()
        .unwrap_or_else(|_| format!("<could not read body: status {status}>"));
    Ok((status, text))
}

fn get_json(url: &str, token: &str) -> Result<(u16, String)> {
    let agent = agent();
    let mut response = agent
        .get(url)
        .header("Accept", "application/json")
        .header("Authorization", &format!("Bearer {token}"))
        .call()
        .map_err(AuthError::from)?;
    let status: u16 = response.status().into();
    let text = response
        .body_mut()
        .read_to_string()
        .unwrap_or_else(|_| format!("<could not read body: status {status}>"));
    Ok((status, text))
}

// ---------------------------------------------------------------------------
// 1. device code flow
// ---------------------------------------------------------------------------

/// The device-code request, as returned by the device-code endpoint.
/// The CLI prints the URL and code to the user, then polls for the token.
#[derive(Clone, Debug)]
pub struct DeviceCode {
    /// URL to tell the user to open in a browser (e.g. microsoft.com/devicelogin).
    pub verification_uri: String,
    /// Code the user types at the URL.
    pub user_code: String,
    /// Opaque, passed back when polling the token endpoint.
    pub device_code: String,
    /// Seconds until the device code expires (typically ~900).
    pub expires_in: u64,
    /// Seconds between token polls (typically 5).
    pub interval: u64,
}

/// Parse a Microsoft token-endpoint success body: the access token plus the
/// refresh token when the grant issued one (`offline_access` scope).
fn parse_ms_token_body(text: &str) -> Result<(String, Option<String>)> {
    let json = Json::parse(text)?;
    let access_token = json
        .get("access_token")
        .and_then(Json::as_str)
        .map(str::to_string)
        .ok_or_else(|| AuthError::new("token response missing access_token"))?;
    let refresh_token = json
        .get("refresh_token")
        .and_then(Json::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    Ok((access_token, refresh_token))
}

/// Build the body for a refresh-token grant (unit-tested).
fn refresh_request_body(client_id: &str, refresh_token: &str) -> String {
    form_encode(&[
        ("client_id", client_id),
        ("grant_type", "refresh_token"),
        ("refresh_token", refresh_token),
    ])
}

/// Trade a Microsoft refresh token for a fresh Microsoft token, then walk the
/// usual chain (Xbox Live → XSTS → Minecraft → profile).  This is how a saved
/// sign-in is renewed without any browser round trip.
pub fn refresh(client_id: &str, refresh_token: &str) -> Result<Account> {
    let (status, text) = post_form(TOKEN_URL, &refresh_request_body(client_id, refresh_token))?;
    if status != 200 {
        // The refresh token may be revoked or expired — surface it clearly so
        // ensure_account can fall back to a fresh device-code sign-in.
        let err = Json::parse(&text)
            .ok()
            .and_then(|j| j.get("error").and_then(Json::as_str).map(str::to_string))
            .unwrap_or_default();
        return Err(AuthError::new(format!(
            "refresh failed (HTTP {status}): {err}"
        )));
    }
    let (ms_token, next_refresh) = parse_ms_token_body(&text)?;
    let (xbl_token, uhs) = xbox_live(&ms_token)?;
    let xsts_token = xsts(&xbl_token)?;
    let access_token = minecraft_login(&uhs, &xsts_token)?;
    let (uuid, username) = profile(&access_token)?;
    Ok(Account {
        access_token,
        uuid,
        uuid_hex: format!("{uuid:032x}"),
        username,
        refresh_token: next_refresh.or_else(|| Some(refresh_token.to_string())),
    })
}

fn parse_device_code_body(text: &str) -> Result<DeviceCode> {
    let json = Json::parse(text)?;
    let user_code = json
        .get("user_code")
        .and_then(Json::as_str)
        .ok_or_else(|| AuthError::new("device code response missing user_code"))?
        .to_string();
    let device_code = json
        .get("device_code")
        .and_then(Json::as_str)
        .ok_or_else(|| AuthError::new("device code response missing device_code"))?
        .to_string();
    let verification_uri = json
        .get("verification_uri")
        .and_then(Json::as_str)
        .unwrap_or("https://microsoft.com/devicelogin")
        .to_string();
    let interval = json
        .get("interval")
        .and_then(Json::as_i64)
        .unwrap_or(DEFAULT_POLL_INTERVAL as i64)
        .max(1) as u64;
    let expires_in = json
        .get("expires_in")
        .and_then(Json::as_i64)
        .unwrap_or(900)
        .max(0) as u64;
    Ok(DeviceCode {
        verification_uri,
        user_code,
        device_code,
        expires_in,
        interval,
    })
}

/// Build the body for a device-code request (unit-tested).
fn device_code_request_body(client_id: &str) -> String {
    form_encode(&[("client_id", client_id), ("scope", MINECRAFT_SCOPE)])
}

/// Extra guidance for the client-id failures Microsoft returns at device-code
/// issuance: `AADSTS700016` (app not found in the consumers tenant — the app
/// was deleted/revoked, or a legacy Live SDK id such as `00000000402b5328`
/// was used on this Azure endpoint) and `AADSTS700038` (not a valid
/// application identifier at all).
fn device_code_error_hint(text: &str) -> Option<&'static str> {
    if text.contains("AADSTS700016") || text.contains("AADSTS700038") {
        Some(
            " — the client id was not found in the Microsoft Accounts tenant \
             (revoked, mistyped, or a legacy Live SDK id used on the wrong \
             endpoint); pass a valid Entra app id with --client-id / \
             MENACE_CLIENT_ID, or drop it to use the built-in default \
             (see docs/auth.md)",
        )
    } else {
        None
    }
}

pub fn device_code(client_id: &str) -> Result<DeviceCode> {
    let (status, text) = post_form(DEVICE_CODE_URL, &device_code_request_body(client_id))?;
    if status != 200 {
        let hint = device_code_error_hint(&text).unwrap_or("");
        return Err(AuthError::new(format!(
            "device code request failed (HTTP {status}): {text}{hint}"
        )));
    }
    parse_device_code_body(&text)
}

/// Poll the token endpoint until the user signs in (or the flow ends).
/// `on_poll` is called once per retry, e.g. for the CLI to re-display progress.
/// Returns the Microsoft access token and, if issued, the refresh token.
pub fn poll_device_token(
    client_id: &str,
    code: &DeviceCode,
    mut on_poll: impl FnMut(),
) -> Result<(String, Option<String>)> {
    let mut interval = code.interval;
    let deadline = std::time::Instant::now() + Duration::from_secs(code.expires_in.min(MAX_POLL_SECONDS));

    loop {
        if std::time::Instant::now() > deadline {
            return Err(AuthError::new(
                "timed out waiting for the sign-in to complete — retry with --online",
            ));
        }
        std::thread::sleep(Duration::from_secs(interval));
        on_poll();
        let body = form_encode(&[
            ("client_id", client_id),
            ("device_code", &code.device_code),
            ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
        ]);
        let (status, text) = post_form(TOKEN_URL, &body)?;
        if status == 200 {
            return parse_ms_token_body(&text);
        }
        // 4xx — parse the error body and decide what to do.
        let json = Json::parse(&text).unwrap_or(Json::Null);
        let err = json.get("error").and_then(Json::as_str).unwrap_or("");
        match err {
            "authorization_pending" => continue,
            "slow_down" => {
                interval += 5;
                continue;
            }
            "access_denied" | "authorization_declined" => {
                return Err(AuthError::new(
                    "you didn't complete the sign-in (or declined it) — retry with --online",
                ))
            }
            "expired_token" => {
                return Err(AuthError::new(
                    "the device code expired before you signed in — retry with --online",
                ))
            }
            _ => {
                return Err(AuthError::new(format!(
                    "device-code sign-in failed (HTTP {status}): {}",
                    json.get("error_description")
                        .and_then(Json::as_str)
                        .unwrap_or(&text)
                )));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 2/3. Xbox Live + XSTS
// ---------------------------------------------------------------------------

/// Authenticate the Microsoft token with Xbox Live. Returns `(xbl_token, uhs)`.
pub fn xbox_live(ms_access_token: &str) -> Result<(String, String)> {
    let body = Json::obj()
        .with(
            "Properties",
            Json::obj()
                .with("AuthMethod", "RPS")
                .with("SiteName", "user.auth.xboxlive.com")
                .with("RpsTicket", format!("d={ms_access_token}")),
        )
        .with("RelyingParty", "http://auth.xboxlive.com")
        .with("TokenType", "JWT");
    let (status, text) = post_json(XBOX_AUTH_URL, &body.to_string(), "application/json")?;
    if status != 200 {
        return Err(AuthError::new(format!(
            "Xbox Live authentication failed (HTTP {status}): {text}"
        )));
    }
    parse_xbox_live_body(&text)
}

fn parse_xbox_live_body(text: &str) -> Result<(String, String)> {
    let json = Json::parse(text)?;
    let token = ["Token", "XToken"]
        .iter()
        .find_map(|k| json.get(k).and_then(Json::as_str).map(str::to_string))
        .ok_or_else(|| AuthError::new("Xbox Live response missing Token"))?;
    let uhs = json
        .path("DisplayClaims.xui.0.uhs")
        .and_then(Json::as_str)
        .ok_or_else(|| AuthError::new("Xbox Live response missing DisplayClaims.xui.0.uhs"))?
        .to_string();
    Ok((token, uhs))
}

/// Exchange the Xbox Live token for an XSTS token.
pub fn xsts(xbl_token: &str) -> Result<String> {
    let body = Json::obj()
        .with(
            "Properties",
            Json::obj()
                .with("SandboxId", "RETAIL")
                .with("UserTokens", Json::from(vec![xbl_token.to_string()])),
        )
        .with("RelyingParty", "rp://api.minecraftservices.com/")
        .with("TokenType", "JWT");
    let (status, text) = post_json(XSTS_URL, &body.to_string(), "application/json")?;
    if status != 200 {
        // XSTS errors carry a machine-readable XErr code.
        let json = Json::parse(&text).unwrap_or(Json::Null);
        let xerr = json.get("XErr").and_then(Json::as_i64);
        return Err(AuthError::new(xbox_xerr_message(status, xerr, &text)));
    }
    parse_xsts_body(&text)
}

fn parse_xsts_body(text: &str) -> Result<String> {
    let json = Json::parse(text)?;
    json.get("Token")
        .and_then(Json::as_str)
        .map(str::to_string)
        .ok_or_else(|| AuthError::new("XSTS response missing Token"))
}

/// Human-readable message for the XSTS error codes documented by Mojang.
fn xbox_xerr_message(status: u16, xerr: Option<i64>, body: &str) -> String {
    let msg = match xerr {
        Some(2148916227) => "this account is banned from Xbox Live".to_string(),
        Some(2148916233) => {
            "this account has no Xbox profile yet — sign into minecraft.net or the official \
             Minecraft launcher once to create one, then try again"
                .to_string()
        }
        Some(2148916235) => "Xbox Live is not available in your country".to_string(),
        Some(2148916236) | Some(2148916237) => {
            "the account needs adult verification on the Xbox page".to_string()
        }
        Some(2148916238) => {
            "the account is a child (under 18) — it must be added to a family first".to_string()
        }
        Some(2148916262) => {
            "invalid request — check that the app you registered is approved for the \
             Minecraft API (https://aka.ms/mce-reviewappid)"
                .to_string()
        }
        Some(code) => format!("Xbox Live rejected the token (error {code})"),
        None => format!("Xbox Live token request failed (HTTP {status})"),
    };
    format!("{msg} ({body})")
}

// ---------------------------------------------------------------------------
// 4/5. Minecraft access token + profile
// ---------------------------------------------------------------------------

/// Exchange an XSTS token for a Minecraft access token (valid 24 h).
/// `uhs` is the user hash from the Xbox Live response.
pub fn minecraft_login(uhs: &str, xsts_token: &str) -> Result<String> {
    let body = Json::obj().with(
        "identityToken",
        format!("XBL3.0 x={uhs};{xsts_token}"),
    );
    let (status, text) = post_json(MC_LOGIN_URL, &body.to_string(), "application/json")?;
    if status != 200 {
        return Err(AuthError::new(format!(
            "Minecraft login failed (HTTP {status}): {text}"
        )));
    }
    parse_minecraft_login_body(&text)
}

fn parse_minecraft_login_body(text: &str) -> Result<String> {
    let json = Json::parse(text)?;
    json.get("access_token")
        .and_then(Json::as_str)
        .map(str::to_string)
        .ok_or_else(|| AuthError::new("Minecraft login response missing access_token"))
}

/// Get the Minecraft profile (real UUID + in-game name) for an access token.
pub fn profile(access_token: &str) -> Result<(u128, String)> {
    let (status, text) = get_json(MC_PROFILE_URL, access_token)?;
    if status == 404 {
        return Err(AuthError::new(
            "this account owns Minecraft but has no profile yet — sign in to minecraft.net \
             or the official Minecraft launcher once to create one, then try again",
        ));
    }
    if status != 200 {
        return Err(AuthError::new(format!(
            "Minecraft profile request failed (HTTP {status}): {text}"
        )));
    }
    parse_profile_body(&text)
}

fn parse_profile_body(text: &str) -> Result<(u128, String)> {
    let json = Json::parse(text)?;
    let id = json
        .get("id")
        .and_then(Json::as_str)
        .ok_or_else(|| AuthError::new("profile response missing id"))?;
    if id.len() != 32 {
        return Err(AuthError::new(format!("profile id has unexpected shape: {id:?}")));
    }
    let uuid = u128::from_str_radix(id, 16)
        .map_err(|e| AuthError::new(format!("could not parse profile id {id:?}: {e}")))?;
    let name = json
        .get("name")
        .and_then(Json::as_str)
        .map(str::to_string)
        .ok_or_else(|| AuthError::new("profile response missing name"))?;
    Ok((uuid, name))
}

// ---------------------------------------------------------------------------
// 6. session join
// ---------------------------------------------------------------------------

/// POST the session join. Called by the bot right inside the Encryption
/// Response handling, before encryption starts.
///
/// `server_hash` is `sha1(server_id + shared_secret + public_key)` in Minecraft's
/// negative-hex format (see `menace_protocol::crypt::server_hash`).
///
/// Returns Ok(204) on success. A 403 means the account can't multiplayer
/// (InsufficientPrivilegesException / UserBannedException). Any other status
/// or network error is surfaced as an error.
pub fn session_join(
    access_token: &str,
    uuid_hex: &str,
    server_hash: &str,
) -> Result<()> {
    let body = Json::obj()
        .with("accessToken", access_token)
        .with("selectedProfile", uuid_hex)
        .with("serverId", server_hash);
    let (status, text) = post_json(SESSION_JOIN_URL, &body.to_string(), "application/json")?;
    match status {
        204 | 200 => Ok(()),
        403 => {
            // The server gives us a machine readable error name here.
            let json = Json::parse(&text).unwrap_or(Json::Null);
            let error = json
                .get("error")
                .and_then(Json::as_str)
                .unwrap_or("unknown");
            let msg = json
                .get("errorMessage")
                .and_then(Json::as_str);
            Err(AuthError::new(match error {
                "InsufficientPrivilegesException" => {
                    "you don't have multiplayer privileges on this account (InsufficientPrivilegesException)".to_string()
                }
                "UserBannedException" => {
                    "this account is banned from multiplayer (UserBannedException)".to_string()
                }
                other => format!("session server forbids the join ({other}){}", msg.map(|m| format!(": {m}")).unwrap_or_default()),
            }))
        }
        other => Err(AuthError::new(format!(
            "session server rejected the join (HTTP {other}): {text}"
        ))),
    }
}

// ---------------------------------------------------------------------------
// full chain
// ---------------------------------------------------------------------------

/// Everything the bot/CLI needs to join an online-mode server.
#[derive(Clone, Debug)]
pub struct Account {
    /// The Minecraft access token (used for the session join).
    pub access_token: String,
    /// The real 128-bit UUID of the profile (the Login Start packet carries it).
    pub uuid: u128,
    /// The UUID as 32 hex characters (no dashes) — session join's selectedProfile.
    pub uuid_hex: String,
    /// The Minecraft profile name — what the server sees in Login Start.
    pub username: String,
    /// The Microsoft refresh token from the latest grant, if the server issued
    /// one.  Keep it around to sign in silently next time (`ensure_account`).
    pub refresh_token: Option<String>,
}

impl Account {
    /// UUID formatted as 32 uppercase hex characters... or lowercase, doesn't
    /// matter to Mojang — the server expects lowercase or mixed case as sent
    /// by the launcher.
    pub fn uuid_with_dashes(&self) -> String {
        let hex = &self.uuid_hex;
        format!(
            "{}-{}-{}-{}-{}",
            &hex[0..8],
            &hex[8..12],
            &hex[12..16],
            &hex[16..20],
            &hex[20..32]
        )
    }
}

/// The device code flow + the whole chain down to the profile. `on_prompt` is
/// called once, with the device-code details, right before polling starts —
/// the CLI prints the sign-in instructions there. `on_poll` is called once per
/// token poll (roughly once per minute while waiting) — e.g. so the CLI can
/// show that the flow is still alive.
///
/// Returns the fully resolved account. Failures are `Err(AuthError)` with a
/// human-readable message.
pub fn authenticate(
    client_id: &str,
    on_prompt: impl FnOnce(&DeviceCode),
    on_poll: impl FnMut(),
) -> Result<Account> {
    let code = device_code(client_id)?;
    on_prompt(&code);
    let (ms_token, refresh_token) = poll_device_token(client_id, &code, on_poll)?;
    let (xbl_token, uhs) = xbox_live(&ms_token)?;
    let xsts_token = xsts(&xbl_token)?;
    let access_token = minecraft_login(&uhs, &xsts_token)?;
    let (uuid, username) = profile(&access_token)?;
    Ok(Account {
        access_token,
        uuid,
        uuid_hex: format!("{uuid:032x}"),
        username,
        refresh_token,
    })
}

// ---------------------------------------------------------------------------
// session persistence: sign in once, then stay signed in
// ---------------------------------------------------------------------------

/// A saved sign-in: enough to silently renew the session next run.
#[derive(Clone, Debug)]
pub struct StoredSession {
    pub username: String,
    pub uuid: String,
    pub refresh_token: String,
    /// The client id the refresh token was issued to. Refresh tokens are
    /// bound to the issuing app, so a token minted for one client id cannot
    /// be redeemed with another (switching `--client-id` therefore means one
    /// fresh sign-in, not a failed refresh first). `None` for session files
    /// written before this was recorded — those are tried as before and fall
    /// back to an interactive sign-in on failure.
    pub client_id: Option<String>,
    pub saved_at_secs: u64,
}

/// Whether `session`'s refresh token may be redeemed with `client_id`:
/// always when the issuing app was not recorded, otherwise only on a match.
fn session_matches_client(session: &StoredSession, client_id: &str) -> bool {
    match &session.client_id {
        Some(id) => id == client_id,
        None => true,
    }
}

/// Default location for the session file: `$MENACE_SESSION_FILE` or
/// `$XDG_CACHE_HOME/menace/session.json`, else `$HOME/.cache/menace/session.json`.
/// Returns `None` when no home directory can be determined (the CLI then
/// refuses `--online` with a helpful message).
pub fn default_session_path() -> Option<std::path::PathBuf> {
    if let Some(p) = std::env::var_os("MENACE_SESSION_FILE") {
        return Some(std::path::PathBuf::from(p));
    }
    let base = match std::env::var_os("XDG_CACHE_HOME") {
        Some(p) if !p.is_empty() => std::path::PathBuf::from(p),
        _ => std::path::PathBuf::from(std::env::var_os("HOME")?).join(".cache"),
    };
    Some(base.join("menace").join("session.json"))
}

/// Load a previously saved session, if the file exists and parses.
pub fn load_session(path: &std::path::Path) -> Result<Option<StoredSession>> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(AuthError::new(format!("reading session file: {e}"))),
    };
    let json = Json::parse(&text)?;
    let field = |name: &str| -> Result<String> {
        json.get(name)
            .and_then(Json::as_str)
            .map(str::to_string)
            .ok_or_else(|| AuthError::new(format!("session file missing {name}")))
    };
    Ok(Some(StoredSession {
        username: field("username")?,
        uuid: field("uuid")?,
        refresh_token: field("refresh_token")?,
        client_id: json
            .get("client_id")
            .and_then(Json::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        saved_at_secs: json
            .get("saved_at")
            .and_then(Json::as_int)
            .unwrap_or(0) as u64,
    }))
}

/// Persist a session (0600 on unix — it holds the account's refresh token).
pub fn save_session(path: &std::path::Path, session: &StoredSession) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| AuthError::new(format!("creating session dir: {e}")))?;
    }
    let mut json = Json::obj()
        .with("username", session.username.clone())
        .with("uuid", session.uuid.clone())
        .with("refresh_token", session.refresh_token.clone())
        .with("saved_at", session.saved_at_secs as i64);
    if let Some(client_id) = &session.client_id {
        json = json.with("client_id", client_id.clone());
    }
    let body = json.to_string();
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(path)
            .map_err(|e| AuthError::new(format!("writing session file: {e}")))?;
        f.write_all(body.as_bytes())
            .map_err(|e| AuthError::new(format!("writing session file: {e}")))?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| AuthError::new(format!("restricting session file: {e}")))?;
    }
    #[cfg(not(unix))]
    std::fs::write(path, body).map_err(|e| AuthError::new(format!("writing session file: {e}")))?;
    Ok(())
}

/// Delete the saved session (CLI `--logout`).
pub fn logout(path: &std::path::Path) -> bool {
    std::fs::remove_file(path).is_ok()
}

/// Resolve the account to use: try the saved session's refresh token first,
/// fall back to the interactive device-code flow, and persist whichever
/// succeeds.  `on_prompt`/`on_poll` are only called when a fresh sign-in is
/// actually needed.
pub fn ensure_account(
    client_id: &str,
    session_path: &std::path::Path,
    on_prompt: impl FnOnce(&DeviceCode),
    on_poll: impl FnMut(),
) -> Result<Account> {
    let saved = load_session(session_path).map_err(|e| {
        AuthError::new(format!("ignoring unreadable session ({e}) — sign in again"))
    });
    if let Ok(Some(session)) = saved {
        // A refresh token only redeems with the client id that issued it;
        // if the user switched apps (e.g. from the built-in default to their
        // own --client-id), skip the doomed refresh and sign in afresh.
        if session_matches_client(&session, client_id) {
            match refresh(client_id, &session.refresh_token) {
                Ok(account) => {
                    let _ = save_session(
                        session_path,
                        &StoredSession {
                            username: account.username.clone(),
                            uuid: account.uuid_hex.clone(),
                            refresh_token: account
                                .refresh_token
                                .clone()
                                .unwrap_or_else(|| session.refresh_token.clone()),
                            client_id: Some(client_id.to_string()),
                            saved_at_secs: std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .map(|d| d.as_secs())
                                .unwrap_or(0),
                        },
                    );
                    return Ok(account);
                }
                // fall through to the interactive flow on any refresh failure
                Err(_) => {}
            }
        }
    }
    let account = authenticate(client_id, on_prompt, on_poll)?;
    let _ = save_session(
        session_path,
        &StoredSession {
            username: account.username.clone(),
            uuid: account.uuid_hex.clone(),
            refresh_token: account
                .refresh_token
                .clone()
                .ok_or_else(|| AuthError::new(
                    "sign-in did not return a refresh token — the app registration needs \
                     the XboxLive.offline_access scope",
                ))?,
            client_id: Some(client_id.to_string()),
            saved_at_secs: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0),
        },
    );
    Ok(account)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn form_encode_percent_encodes_spaces_and_separators() {
        let out = form_encode(&[
            ("client_id", "9ea3e-value"),
            ("scope", "XboxLive.SignIn XboxLive.offline_access"),
            ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
        ]);
        assert!(out.contains("client_id=9ea3e-value"));
        assert!(out.contains("scope=XboxLive.SignIn%20XboxLive.offline_access"));
        assert!(out.contains("grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Adevice_code"));
        // ampersands inside values must not break the query string
        let out = form_encode(&[("scope", "a&b")]);
        assert!(out.contains("a%26b"));
    }

    #[test]
    fn parse_device_code_body_extracts_the_fields() {
        let json = r#"{"device_code":"abc-def","user_code":"WXYZ-1234","verification_uri":"https://microsoft.com/devicelogin","expires_in":900,"interval":5}"#;
        let code = parse_device_code_body(json).unwrap();
        assert_eq!(code.user_code, "WXYZ-1234");
        assert_eq!(code.device_code, "abc-def");
        assert_eq!(code.verification_uri, "https://microsoft.com/devicelogin");
        assert_eq!(code.interval, 5);
        assert_eq!(code.expires_in, 900);
    }

    #[test]
    fn parse_device_code_body_uses_defaults_for_missing_interval_and_uri() {
        let json = r#"{"device_code":"abc-def","user_code":"WXYZ-1234"}"#;
        let code = parse_device_code_body(json).unwrap();
        assert_eq!(code.verification_uri, "https://microsoft.com/devicelogin");
        assert_eq!(code.interval, DEFAULT_POLL_INTERVAL);
        assert_eq!(code.expires_in, 900);
    }

    #[test]
    fn parse_device_code_body_rejects_missing_code() {
        assert!(parse_device_code_body(r#"{"device_code":"x"}"#).is_err());
    }

    #[test]
    fn parse_xbox_live_body_reads_both_token_keys_and_the_user_hash() {
        for key in ["Token", "XToken"] {
            let json = format!(
                r#"{{"{key}":"xbl-token","DisplayClaims":{{"xui":[{{"uhs":"userhash-1"}}]}}}}"#
            );
            let (token, uhs) = parse_xbox_live_body(&json).unwrap();
            assert_eq!(token, "xbl-token");
            assert_eq!(uhs, "userhash-1");
        }
        let json = r#"{"Token":"xbl-token"}"#;
        assert!(parse_xbox_live_body(json).is_err());
    }

    #[test]
    fn parse_xsts_body_requires_the_token() {
        assert_eq!(parse_xsts_body(r#"{"Token":"xsts-1"}"#).unwrap(), "xsts-1");
        assert!(parse_xsts_body(r#"{"Nope":"x"}"#).is_err());
    }

    #[test]
    fn parse_minecraft_login_body_requires_the_access_token() {
        assert_eq!(
            parse_minecraft_login_body(
                r#"{"username":"some-thing","roles":[],"access_token":"mc-jwt","token_type":"Bearer","expires_in":86400}"#
            )
            .unwrap(),
            "mc-jwt"
        );
        assert!(parse_minecraft_login_body(r#"{"roles":[]}"#).is_err());
    }

    #[test]
    fn parse_profile_body_reads_uuid_and_name() {
        let id = "986dec87b7ec47ff89ff033fdb95c4b5";
        let json = format!(
            r#"{{"id":"{id}","name":"Steve","skins":[],"capes":[]}}"#
        );
        let (uuid, name) = parse_profile_body(&json).unwrap();
        assert_eq!(u128::from_str_radix(id, 16).unwrap(), uuid);
        assert_eq!(name, "Steve");
    }

    #[test]
    fn parse_profile_body_rejects_bad_shape() {
        assert!(parse_profile_body(r#"{"id":"short","name":"X"}"#).is_err());
        assert!(parse_profile_body(r#"{"id":"986dec87b7ec47ff89ff033fdb95c4b5"}"#).is_err());
    }

    #[test]
    fn xbox_xerr_message_maps_known_codes() {
        assert!(xbox_xerr_message(400, Some(2148916233), "{}").contains("no Xbox profile"));
        assert!(xbox_xerr_message(400, Some(2148916238), "{}").contains("child"));
        assert!(xbox_xerr_message(400, Some(2148916227), "{}").contains("banned"));
        assert!(xbox_xerr_message(400, Some(2148916235), "{}").contains("country"));
        assert!(xbox_xerr_message(400, Some(2148916262), "{}").contains("aka.ms/mce-reviewappid"));
        assert!(xbox_xerr_message(400, Some(42), "{}").contains("error 42"));
        assert!(xbox_xerr_message(400, None, "{}").contains("HTTP 400"));
    }

    #[test]
    fn account_uuid_with_dashes_formats_correctly() {
        let account = Account {
            access_token: "tok".into(),
            uuid: 0x986dec87b7ec47ff89ff033fdb95c4b5u128,
            uuid_hex: "986dec87b7ec47ff89ff033fdb95c4b5".into(),
            username: "Steve".into(),
            refresh_token: Some("rt".into()),
        };
        assert_eq!(
            account.uuid_with_dashes(),
            "986dec87-b7ec-47ff-89ff-033fdb95c4b5"
        );
    }

    #[test]
    fn refresh_request_body_has_the_right_grant() {
        let out = refresh_request_body("client-abc", "M.R3_REFRESH");
        assert!(out.contains("client_id=client-abc"));
        assert!(out.contains("grant_type=refresh_token"));
        assert!(out.contains("refresh_token=M.R3_REFRESH"));
        assert!(!out.contains("scope="));
    }

    #[test]
    fn parse_ms_token_body_keeps_the_refresh_token() {
        let (access, refresh) = parse_ms_token_body(
            r#"{"token_type":"Bearer","expires_in":86399,"access_token":"M.C511","refresh_token":"M.R3_BL1"}"#,
        )
        .unwrap();
        assert_eq!(access, "M.C511");
        assert_eq!(refresh.as_deref(), Some("M.R3_BL1"));
        // a grant without offline_access yields None, not an error
        let (access, refresh) = parse_ms_token_body(r#"{"access_token":"x"}"#).unwrap();
        assert_eq!(access, "x");
        assert!(refresh.is_none());
    }

    #[test]
    fn sessions_round_trip_through_the_store() {
        let path = std::env::temp_dir().join(format!(
            "menace-test-session-{}.json",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        assert!(load_session(&path).unwrap().is_none());

        save_session(
            &path,
            &StoredSession {
                username: "Steve".into(),
                uuid: "986dec87b7ec47ff89ff033fdb95c4b5".into(),
                refresh_token: "M.R3_BL1".into(),
                client_id: Some(DEFAULT_CLIENT_ID.to_string()),
                saved_at_secs: 1_700_000_000,
            },
        )
        .unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "session file must be owner-only");
        }

        let loaded = load_session(&path).unwrap().unwrap();
        assert_eq!(loaded.username, "Steve");
        assert_eq!(loaded.uuid, "986dec87b7ec47ff89ff033fdb95c4b5");
        assert_eq!(loaded.refresh_token, "M.R3_BL1");
        assert_eq!(loaded.client_id.as_deref(), Some(DEFAULT_CLIENT_ID));
        assert_eq!(loaded.saved_at_secs, 1_700_000_000);

        assert!(logout(&path));
        assert!(load_session(&path).unwrap().is_none());
    }

    #[test]
    fn load_session_rejects_incomplete_files() {
        let path = std::env::temp_dir().join(format!(
            "menace-test-session-bad-{}.json",
            std::process::id()
        ));
        std::fs::write(&path, r#"{"username":"Steve"}"#).unwrap();
        assert!(load_session(&path).is_err(), "missing fields must error");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn default_client_id_is_prisms_public_app_id() {
        // Pinned on purpose: this is the zero-config default (Prism
        // Launcher's published public client id). Changing it needs the
        // same live device-code verification described on the constant.
        assert_eq!(DEFAULT_CLIENT_ID, "c36a9fb6-4f2a-41ff-90bd-ae7cc92031eb");
        // GUID shape: 8-4-4-4-12 hex digits.
        assert_eq!(DEFAULT_CLIENT_ID.len(), 36);
        assert_eq!(DEFAULT_CLIENT_ID.matches('-').count(), 4);
        assert!(DEFAULT_CLIENT_ID
            .chars()
            .all(|c| c.is_ascii_hexdigit() || c == '-'));
    }

    #[test]
    fn device_code_request_body_asks_for_the_minecraft_scope() {
        let out = device_code_request_body(DEFAULT_CLIENT_ID);
        assert!(out.contains(&format!("client_id={DEFAULT_CLIENT_ID}")));
        // The offline_access half is load-bearing: without it the first
        // sign-in returns no refresh token and cannot be persisted.
        assert!(out.contains("scope=XboxLive.SignIn%20XboxLive.offline_access"));
    }

    #[test]
    fn device_code_error_hint_only_for_unknown_app() {
        let not_found = r#"{"error":"unauthorized_client","error_description":"AADSTS700016: Application with identifier 'x' was not found"}"#;
        let hint = device_code_error_hint(not_found).expect("700016 needs a hint");
        assert!(hint.contains("--client-id"));
        let bad_id = r#"{"error":"unauthorized_client","error_description":"AADSTS700038: x is not a valid application identifier"}"#;
        assert!(device_code_error_hint(bad_id).is_some());
        assert!(device_code_error_hint(r#"{"error":"invalid_request"}"#).is_none());
        // authorization_pending carries AADSTS70016 (five digits) at the
        // token endpoint — that must not be mistaken for app-not-found.
        assert!(device_code_error_hint("AADSTS70016: not yet authorized").is_none());
    }

    #[test]
    fn load_session_without_client_id_is_legacy_but_usable() {
        let path = std::env::temp_dir().join(format!(
            "menace-test-session-legacy-{}.json",
            std::process::id()
        ));
        std::fs::write(
            &path,
            r#"{"username":"Steve","uuid":"986dec87b7ec47ff89ff033fdb95c4b5","refresh_token":"M.R3_OLD","saved_at":1700000000}"#,
        )
        .unwrap();
        let loaded = load_session(&path).unwrap().unwrap();
        assert_eq!(loaded.client_id, None);
        // Unrecorded issuing app: still try the refresh (historical behaviour).
        assert!(session_matches_client(&loaded, DEFAULT_CLIENT_ID));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn session_client_id_must_match_for_refresh() {
        let session = StoredSession {
            username: "Steve".into(),
            uuid: "986dec87b7ec47ff89ff033fdb95c4b5".into(),
            refresh_token: "M.R3_BL1".into(),
            client_id: Some(DEFAULT_CLIENT_ID.to_string()),
            saved_at_secs: 0,
        };
        assert!(session_matches_client(&session, DEFAULT_CLIENT_ID));
        assert!(!session_matches_client(
            &session,
            "11111111-2222-3333-4444-555555555555"
        ));
    }
}
