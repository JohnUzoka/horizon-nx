//! In-game Microsoft sign-in for Switch: OAuth device code, Xbox Live, XSTS and
//! Minecraft ownership/profile. The launcher supplies the desktop account as before.
//! Switch stores its account in the game folder on the SD card until sign-out.
//! Configure a Minecraft-services-approved Azure app through HORIZON_MSA_CLIENT_ID
//! at build time or in the runtime environment (env.txt on Switch).
mod persistence;
pub use persistence::{SignIn, State, has_saved_credentials, resume_in_background, sign_out};

use serde_json::{Value, json};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const SCOPE: &str = "XboxLive.signin offline_access";
const MICROSOFT: &str = "https://login.microsoftonline.com/consumers/oauth2/v2.0";
const XBOX_USER: &str = "https://user.auth.xboxlive.com/user/authenticate";
const XSTS: &str = "https://xsts.auth.xboxlive.com/xsts/authorize";
const MINECRAFT: &str = "https://api.minecraftservices.com";

/// The configured Azure app: the run-time variable wins over the build-time one; empty means none.
fn client_id() -> Option<String> {
    std::env::var("HORIZON_MSA_CLIENT_ID")
        .ok()
        .or_else(|| option_env!("HORIZON_MSA_CLIENT_ID").map(str::to_owned))
        .map(|id| match id.trim() {
            trimmed if trimmed.len() == id.len() => id,
            trimmed => trimmed.to_owned(),
        })
        .filter(|id| !id.is_empty())
}

/// Whether `client_id` is env.txt's (the run-time variable) rather than the build's own.
fn client_id_from_env() -> bool {
    std::env::var("HORIZON_MSA_CLIENT_ID").is_ok_and(|id| !id.trim().is_empty())
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn request(method: &str, url: &str) -> ureq::Request {
    ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(20))
        .user_agent(&format!("Horizon/{}", horizon_core::release::VERSION))
        .build()
        .request(method, url)
}

enum Body<'a> {
    Form(Vec<(&'a str, &'a str)>),
    Json(Value),
}

/// One request: the status and the JSON body (null when there is none). Transport errors name
/// the service, never the URL or the request.
fn send(request: ureq::Request, body: Option<Body>, service: &str) -> Result<(u16, Value), String> {
    let result = match body {
        None => request.call(),
        Some(Body::Form(fields)) => request.send_form(&fields),
        Some(Body::Json(value)) => request
            .set("Content-Type", "application/json")
            .set("Accept", "application/json")
            .send_string(&value.to_string()),
    };
    let response = match result {
        Ok(r) => r,
        Err(ureq::Error::Status(_, r)) => r,
        Err(ureq::Error::Transport(_)) => {
            return Err(format!(
                "Could not reach {service}. Check the Switch's internet connection."
            ));
        }
    };
    let status = response.status();
    let text = response.into_string().unwrap_or_default();
    Ok((status, serde_json::from_str(&text).unwrap_or(Value::Null)))
}

fn str_field(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_owned)
}

// ----- The device-code flow ----------------------------------------------------------------------

/// What the player types at the verification page.
struct DeviceCode {
    user_code: String,
    verification_uri: String,
    interval: u64,
    expires_at: u64,
    device_code: String,
}

struct MsTokens {
    access: String,
    refresh: String,
}

fn device_code(client_id: &str) -> Result<DeviceCode, String> {
    let (status, v) = send(
        request("POST", &format!("{MICROSOFT}/devicecode")),
        Some(Body::Form(vec![("client_id", client_id), ("scope", SCOPE)])),
        "Microsoft",
    )?;
    match (
        status,
        str_field(&v, "user_code"),
        str_field(&v, "device_code"),
    ) {
        (200, Some(user_code), Some(device_code)) => Ok(DeviceCode {
            user_code,
            verification_uri: str_field(&v, "verification_uri")
                .unwrap_or_else(|| "https://www.microsoft.com/link".into()),
            interval: v
                .get("interval")
                .and_then(Value::as_u64)
                .unwrap_or(5)
                .max(1),
            expires_at: now() + v.get("expires_in").and_then(Value::as_u64).unwrap_or(900),
            device_code,
        }),
        _ => Err(oauth_error(&v, status, "the sign-in code request")),
    }
}

/// The player's message for a refused OAuth request at `step`; Microsoft's own error, its
/// AADSTS code and description go to log.txt, which the message alone can't tell apart.
fn oauth_error(v: &Value, status: u16, step: &str) -> String {
    log::warn!("Horizon: Microsoft refused {step}: HTTP {status}, {}", oauth_detail(v));
    oauth_message(v, client_id_from_env())
}

/// `error` and the first sentence of `error_description` (AADSTS code included), without the
/// trace and correlation ids and timestamp Microsoft appends.
fn oauth_detail(v: &Value) -> String {
    let error = v.get("error").and_then(Value::as_str).unwrap_or("no error field");
    let description = v
        .get("error_description")
        .and_then(Value::as_str)
        .map(|d| d.split(" Trace ID:").next().unwrap_or(d).trim())
        .unwrap_or("");
    if description.is_empty() { error.into() } else { format!("{error}: {description}") }
}

fn oauth_message(v: &Value, client_id_from_env: bool) -> String {
    match v.get("error").and_then(Value::as_str) {
        Some("authorization_declined") => "Sign-in was declined in the browser.".into(),
        Some("expired_token") => "The sign-in code expired. Try again.".into(),
        Some("bad_verification_code") => "The sign-in code was not recognised. Try again.".into(),
        Some("invalid_grant") => "Your Microsoft sign-in expired. Sign in again.".into(),
        // A HORIZON_MSA_CLIENT_ID left in env.txt from before 0.3.2, when players registered
        // their own app, overrides the build's approved one.
        Some("invalid_client" | "unauthorized_client") if client_id_from_env => {
            "Microsoft refused the HORIZON_MSA_CLIENT_ID in env.txt. Remove that line to use \
             Horizon's built-in sign-in, then restart."
                .into()
        }
        Some("invalid_client" | "unauthorized_client") => {
            "Microsoft refused this build's app registration (client ID).".into()
        }
        Some(other) => format!("Microsoft sign-in failed ({other})."),
        None => "Microsoft sign-in failed.".into(),
    }
}

fn ms_tokens(status: u16, v: &Value, step: &str) -> Result<MsTokens, String> {
    match (
        status,
        str_field(v, "access_token"),
        str_field(v, "refresh_token"),
    ) {
        (200, Some(access), Some(refresh)) => Ok(MsTokens { access, refresh }),
        _ => Err(oauth_error(v, status, step)),
    }
}

/// Poll the token endpoint as asked until the player has signed in, the code expires, or
/// `cancelled` says stop.
fn wait_for_sign_in(
    client_id: &str,
    code: &DeviceCode,
    cancelled: &dyn Fn() -> bool,
) -> Result<MsTokens, String> {
    let mut interval = code.interval;
    loop {
        let until = Instant::now() + Duration::from_secs(interval);
        while Instant::now() < until {
            if cancelled() {
                return Err(CANCELLED.into());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        if now() > code.expires_at {
            return Err("The sign-in code expired. Try again.".into());
        }
        let (status, v) = send(
            request("POST", &format!("{MICROSOFT}/token")),
            Some(Body::Form(vec![
                ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                ("client_id", client_id),
                ("device_code", &code.device_code),
            ])),
            "Microsoft",
        )?;
        match v.get("error").and_then(Value::as_str) {
            Some("authorization_pending") => {}
            Some("slow_down") => interval += 5,
            _ => return ms_tokens(status, &v, "the sign-in (token after the code)"),
        }
    }
}

const CANCELLED: &str = "Sign-in cancelled.";

fn refresh_ms(client_id: &str, refresh: &str) -> Result<MsTokens, String> {
    let (status, v) = send(
        request("POST", &format!("{MICROSOFT}/token")),
        Some(Body::Form(vec![
            ("grant_type", "refresh_token"),
            ("client_id", client_id),
            ("refresh_token", refresh),
            ("scope", SCOPE),
        ])),
        "Microsoft",
    )?;
    ms_tokens(status, &v, "the saved sign-in's refresh")
}

// ----- Xbox Live, XSTS, Minecraft ----------------------------------------------------------------

fn xsts_error(code: u64) -> String {
    match code {
        2148916233 => "This Microsoft account has no Xbox profile yet. Sign in once at xbox.com to create one, then try again.".into(),
        2148916235 => "Xbox Live is not available in your country or region.".into(),
        2148916236 | 2148916237 => "This account needs adult verification on xbox.com before it can play.".into(),
        2148916238 => "This is a child account: an adult has to add it to a Microsoft family first.".into(),
        other => format!("Xbox Live refused the sign-in (error {other})."),
    }
}

/// A refused Xbox Live or Minecraft services step to log.txt: the status and the body's error
/// fields (never a token: refusals carry none, and only these fields are read).
fn log_refusal(step: &str, status: u16, v: &Value) {
    let fields: Vec<String> = ["error", "errorType", "errorMessage", "XErr", "Message"]
        .iter()
        .filter_map(|key| v.get(*key).map(|value| format!("{key} {value}")))
        .collect();
    log::warn!("Horizon: {step} refused: HTTP {status}; {}", fields.join(", "));
}

struct Minecraft {
    token: String,
    expires_at: u64,
    xuid: Option<String>,
}

fn minecraft_login(ms_access: &str) -> Result<Minecraft, String> {
    let (status, xbl) = send(
        request("POST", XBOX_USER),
        Some(Body::Json(json!({
            "Properties": {
                "AuthMethod": "RPS",
                "SiteName": "user.auth.xboxlive.com",
                "RpsTicket": format!("d={ms_access}"),
            },
            "RelyingParty": "http://auth.xboxlive.com",
            "TokenType": "JWT",
        }))),
        "Xbox Live",
    )?;
    let Some(xbl_token) = str_field(&xbl, "Token").filter(|_| status == 200) else {
        log_refusal("Xbox Live user authentication", status, &xbl);
        return Err("Xbox Live refused the sign-in.".into());
    };
    let (status, xsts) = send(
        request("POST", XSTS),
        Some(Body::Json(json!({
            "Properties": { "SandboxId": "RETAIL", "UserTokens": [xbl_token] },
            "RelyingParty": "rp://api.minecraftservices.com/",
            "TokenType": "JWT",
        }))),
        "Xbox Live",
    )?;
    if let Some(code) = xsts.get("XErr").and_then(Value::as_u64) {
        log_refusal("Xbox Live XSTS authorization", status, &xsts);
        return Err(xsts_error(code));
    }
    let claims = xsts.pointer("/DisplayClaims/xui/0");
    let (Some(xsts_token), Some(uhs)) = (
        str_field(&xsts, "Token").filter(|_| status == 200),
        claims.and_then(|c| str_field(c, "uhs")),
    ) else {
        log_refusal("Xbox Live XSTS authorization", status, &xsts);
        return Err("Xbox Live refused the sign-in.".into());
    };
    let xuid = claims.and_then(|c| str_field(c, "xid"));
    let xtoken = format!("XBL3.0 x={uhs};{xsts_token}");
    let lifetime = |v: &Value| v.get("expires_in").and_then(Value::as_u64).unwrap_or(86400);
    // `launcher/login` first, as the launcher does (a new account's `login_with_xbox` token names
    // no profile); `login_with_xbox` stays the fallback.
    match send(
        request("POST", &format!("{MINECRAFT}/launcher/login")),
        Some(Body::Json(
            json!({ "xtoken": xtoken, "platform": "PC_LAUNCHER" }),
        )),
        "the Minecraft services",
    ) {
        Ok((200, v)) if v.get("access_token").is_some_and(Value::is_string) => {
            return Ok(Minecraft {
                token: str_field(&v, "access_token").unwrap_or_default(),
                expires_at: now() + lifetime(&v),
                xuid,
            });
        }
        // login_with_xbox below decides whether the sign-in fails: info only.
        Ok((status, _)) => log::info!("Horizon: Minecraft launcher/login: HTTP {status}, trying login_with_xbox"),
        Err(e) => log::info!("Horizon: Minecraft launcher/login: {e} (trying login_with_xbox)"),
    }
    let (status, mc) = send(
        request(
            "POST",
            &format!("{MINECRAFT}/authentication/login_with_xbox"),
        ),
        Some(Body::Json(json!({ "identityToken": xtoken }))),
        "the Minecraft services",
    )?;
    if status != 200 || mc.get("access_token").is_none() {
        log_refusal("Minecraft login_with_xbox", status, &mc);
    }
    match (status, str_field(&mc, "access_token")) {
        (200, Some(token)) => Ok(Minecraft {
            token,
            expires_at: now() + lifetime(&mc),
            xuid,
        }),
        // New Azure apps are refused until Mojang approves them (Minecraft API access).
        (403, _) => Err(
            "The Minecraft services refused this build: its app is not approved by Mojang yet."
                .into(),
        ),
        (429, _) => Err("Too many sign-ins in a short time. Wait a minute and try again.".into()),
        _ => Err("The Minecraft services refused the sign-in.".into()),
    }
}

fn bearer(request: ureq::Request, token: &str) -> ureq::Request {
    request.set("Authorization", &format!("Bearer {token}"))
}

/// Whether the account owns Minecraft: Java Edition (Game Pass included).
fn owns_game(token: &str) -> Result<bool, String> {
    let (status, v) = send(
        bearer(
            request("GET", &format!("{MINECRAFT}/entitlements/mcstore")),
            token,
        ),
        None,
        "the Minecraft services",
    )?;
    if status != 200 {
        log_refusal("Minecraft entitlements", status, &v);
        return Err("Could not check which games this account owns.".into());
    }
    Ok(v.get("items")
        .and_then(Value::as_array)
        .is_some_and(|items| {
            items.iter().any(|i| {
                matches!(
                    i.get("name").and_then(Value::as_str),
                    Some("game_minecraft" | "product_minecraft")
                )
            })
        }))
}

/// The profile's name and UUID (without dashes); none when the account has no profile.
fn profile(token: &str) -> Result<Option<(String, String)>, String> {
    let (status, v) = send(
        bearer(
            request("GET", &format!("{MINECRAFT}/minecraft/profile")),
            token,
        ),
        None,
        "the Minecraft services",
    )?;
    if status == 404 {
        return Ok(None);
    }
    match (str_field(&v, "name"), str_field(&v, "id")) {
        (Some(name), Some(id)) => Ok(Some((name, id.replace('-', "").to_lowercase()))),
        _ => {
            log_refusal("Minecraft profile", status, &v);
            Err("Could not read the Minecraft profile.".into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Microsoft's reply to a client ID it doesn't know (/consumers devicecode, 2026-12-02).
    fn refused() -> Value {
        json!({
            "error": "unauthorized_client",
            "error_description": "AADSTS700038: 00000000-0000-0000-0000-000000000000 is not a valid application identifier. Trace ID: 75073f27-221f-4c8e-85bf-672b1bbcff02 Correlation ID: c76368d0 Timestamp: 2026-12-02 15:29:27Z",
            "error_codes": [700038],
        })
    }

    #[test]
    fn a_refused_client_id_from_env_txt_is_named_as_the_cause() {
        assert!(oauth_message(&refused(), true).contains("HORIZON_MSA_CLIENT_ID in env.txt"));
        assert!(!oauth_message(&refused(), false).contains("env.txt"));
    }

    #[test]
    fn the_logged_detail_keeps_the_aadsts_code_and_drops_the_trace() {
        assert_eq!(
            oauth_detail(&refused()),
            "unauthorized_client: AADSTS700038: 00000000-0000-0000-0000-000000000000 is not a valid application identifier."
        );
    }
}
