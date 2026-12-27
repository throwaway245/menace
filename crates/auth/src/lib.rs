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
//! Minecraft API will work.
//!
//! # Example
//!
//! ```no_run
//! let account = menace_auth::authenticate(
//!     "<client-id>",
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

/// The only scope Minecraft needs; the launcher sends exactly this (plus
/// `offline_access`, which only adds a refresh token this client never uses).
pub const MINECRAFT_SCOPE: &str = "XboxLive.signin";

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

pub fn device_code(client_id: &str) -> Result<DeviceCode> {
    let body = form_encode(&[("client_id", client_id), ("scope", MINECRAFT_SCOPE)]);
    let (status, text) = post_form(DEVICE_CODE_URL, &body)?;
    if status != 200 {
        return Err(AuthError::new(format!(
            "device code request failed (HTTP {status}): {text}"
        )));
    }
    parse_device_code_body(&text)
}

/// Poll the token endpoint until the user signs in (or the flow ends).
/// `on_poll` is called once per retry, e.g. for the CLI to re-display progress.
/// Returns the Microsoft access token.
pub fn poll_device_token(
    client_id: &str,
    code: &DeviceCode,
    mut on_poll: impl FnMut(),
) -> Result<String> {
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
            let json = Json::parse(&text)?;
            return json
                .get("access_token")
                .and_then(Json::as_str)
                .map(str::to_string)
                .ok_or_else(|| AuthError::new("token response missing access_token"));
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
    let ms_token = poll_device_token(client_id, &code, on_poll)?;
    let (xbl_token, uhs) = xbox_live(&ms_token)?;
    let xsts_token = xsts(&xbl_token)?;
    let access_token = minecraft_login(&uhs, &xsts_token)?;
    let (uuid, username) = profile(&access_token)?;
    Ok(Account {
        access_token,
        uuid,
        uuid_hex: format!("{uuid:032x}"),
        username,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn form_encode_percent_encodes_spaces_and_separators() {
        let out = form_encode(&[
            ("client_id", "9ea3e-value"),
            ("scope", "XboxLive.signin offline_access"),
            ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
        ]);
        assert!(out.contains("client_id=9ea3e-value"));
        assert!(out.contains("scope=XboxLive.signin%20offline_access"));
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
        };
        assert_eq!(
            account.uuid_with_dashes(),
            "986dec87-b7ec-47ff-89ff-033fdb95c4b5"
        );
    }
}
