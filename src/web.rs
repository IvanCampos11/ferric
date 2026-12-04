//! Shared bits for HTML pages: flash messages, session cookie, catchers and
//! security headers.

use rocket::fairing::{Fairing, Info, Kind};
use rocket::http::{Cookie, CookieJar, SameSite, Status};
use rocket::request::{FlashMessage, Request};
use rocket::response::{Flash, Redirect};
use rocket::{catch, catchers, get, routes, Catcher, Response, Route};
use rocket_dyn_templates::tera::{self, Value};
use rocket_dyn_templates::Engines;
use serde::Serialize;

use crate::auth::SESSION_COOKIE;
use crate::config::Config;
use crate::error::{Error, Result};

/// Result type for form POST handlers: redirect somewhere with a message.
pub type FormResult = Result<Flash<Redirect>>;

/// Turn user-caused errors (4xx) into a flash message on `to`; let server
/// errors through to the error page.
pub fn flash_error(to: impl Into<String>, error: Error) -> FormResult {
    if error.status().code < 500 {
        Ok(Flash::error(Redirect::to(to.into()), error.to_string()))
    } else {
        Err(error)
    }
}

pub fn flash_success(to: impl Into<String>, message: impl Into<String>) -> FormResult {
    Ok(Flash::success(Redirect::to(to.into()), message.into()))
}

#[derive(Serialize)]
pub struct FlashView {
    pub kind: String,
    pub message: String,
}

pub fn flash_view(flash: Option<FlashMessage<'_>>) -> Option<FlashView> {
    flash.map(|flash| FlashView {
        kind: flash.kind().to_string(),
        message: flash.message().to_string(),
    })
}

pub fn set_session_cookie(cookies: &CookieJar<'_>, config: &Config, token: String) {
    let cookie = Cookie::build((SESSION_COOKIE, token))
        .path("/")
        .http_only(true)
        .same_site(SameSite::Lax)
        .secure(config.secure_cookies())
        .max_age(time::Duration::days(config.auth.session_ttl_days));
    cookies.add(cookie);
}

pub fn clear_session_cookie(cookies: &CookieJar<'_>) {
    cookies.remove(Cookie::build(SESSION_COOKIE).path("/"));
}

/// Register custom Tera filters.
pub fn customize_templates(engines: &mut Engines) {
    engines.tera.register_filter(
        "bytes",
        |value: &Value, _: &std::collections::HashMap<String, Value>| {
            let bytes = value
                .as_i64()
                .ok_or_else(|| tera::Error::msg("bytes filter expects an integer"))?;
            Ok(Value::String(crate::util::format_bytes(bytes)))
        },
    );
    engines.tera.register_filter(
        "duration",
        |value: &Value, _: &std::collections::HashMap<String, Value>| {
            let seconds = value
                .as_i64()
                .ok_or_else(|| tera::Error::msg("duration filter expects an integer"))?;
            let (hours, minutes) = (seconds / 3600, (seconds % 3600) / 60);
            Ok(Value::String(if hours > 0 {
                format!("{hours}h {minutes}m")
            } else {
                format!("{minutes}m")
            }))
        },
    );
    // RFC 3339 → "2026-11-24 13:05" for display.
    engines.tera.register_filter(
        "datetime",
        |value: &Value, _: &std::collections::HashMap<String, Value>| {
            let text = value.as_str().unwrap_or_default();
            Ok(Value::String(
                text.get(..16).unwrap_or(text).replace('T', " "),
            ))
        },
    );
}

/// Where [`CrossSiteGuard`] sends forged form submissions.
#[get("/cross-site-refused")]
fn cross_site_refused() -> Error {
    Error::Forbidden
}

#[get("/health")]
fn health() -> &'static str {
    "ok"
}

pub fn routes() -> Vec<Route> {
    routes![health, cross_site_refused]
}

// -------------------------------------------------------------- catchers

#[catch(401)]
fn unauthorized(request: &Request<'_>) -> std::result::Result<Redirect, Error> {
    if request.uri().path().starts_with("/api/") {
        return Err(Error::Unauthorized);
    }
    let next = request.uri().to_string();
    Ok(Redirect::to(rocket::uri!(crate::auth::routes::login_page(
        next = Some(next)
    ))))
}

#[catch(403)]
fn forbidden() -> Error {
    Error::Forbidden
}

#[catch(404)]
fn not_found() -> Error {
    Error::NotFound
}

#[catch(422)]
fn unprocessable() -> Error {
    Error::bad_request("the submitted data was invalid")
}

#[catch(default)]
fn default_catcher(status: Status, _: &Request<'_>) -> Error {
    match status.code {
        400 => Error::bad_request("bad request"),
        413 => Error::bad_request("request is too large"),
        code if code < 500 => Error::bad_request(status.reason_lossy()),
        _ => Error::Internal(format!("unhandled status {status}")),
    }
}

pub fn catchers() -> Vec<Catcher> {
    catchers![
        unauthorized,
        forbidden,
        not_found,
        unprocessable,
        default_catcher
    ]
}

// ---------------------------------------------------------- security headers

/// Adds conservative security headers to every response.
pub struct SecurityHeaders;

#[rocket::async_trait]
impl Fairing for SecurityHeaders {
    fn info(&self) -> Info {
        Info {
            name: "Security headers",
            kind: Kind::Response,
        }
    }

    async fn on_response<'r>(&self, _: &'r Request<'_>, response: &mut Response<'r>) {
        response.set_raw_header(
            "Content-Security-Policy",
            "default-src 'self'; img-src 'self' data:; style-src 'self'; script-src 'self'; \
             object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'",
        );
        response.set_raw_header("X-Content-Type-Options", "nosniff");
        response.set_raw_header("X-Frame-Options", "DENY");
        response.set_raw_header("Referrer-Policy", "same-origin");
    }
}

// ------------------------------------------------------------ CSRF guard

/// Refuses browser form submissions that come from another site.
///
/// Session cookies are `SameSite=Lax`, which stops other *sites*, but not
/// other apps on the same domain (`*.home.example.com` in a homelab): any of
/// them could otherwise submit Ferric's admin forms for a signed-in admin.
/// Browsers say where a request comes from (`Sec-Fetch-Site`, `Origin`);
/// anything that isn't Ferric itself is turned into a 403 before a handler
/// runs. Requests without those headers (curl, scripts, old browsers) can't
/// carry a victim's cookies anyway and pass. The client API under `/api/`
/// uses bearer tokens, not cookies, so it isn't affected.
pub struct CrossSiteGuard {
    /// `host[:port]` of `server.public_url`.
    public_host: String,
}

impl CrossSiteGuard {
    pub fn new(config: &Config) -> Self {
        Self {
            public_host: host_of(&config.server.public_url).to_ascii_lowercase(),
        }
    }

    fn allowed(&self, request: &Request<'_>) -> bool {
        let headers = request.headers();
        if let Some(site) = headers.get_one("Sec-Fetch-Site") {
            // "none": typed in or opened from a bookmark.
            return matches!(site, "same-origin" | "none");
        }
        match headers.get_one("Origin") {
            None => true,
            Some(origin) => {
                let origin = host_of(origin).to_ascii_lowercase();
                let own_host = headers
                    .get_one("Host")
                    .map(str::to_ascii_lowercase)
                    .unwrap_or_default();
                !origin.is_empty() && (origin == self.public_host || origin == own_host)
            }
        }
    }
}

/// `https://games.example.com:8443/x` → `games.example.com:8443`.
fn host_of(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    rest.split(['/', '?', '#']).next().unwrap_or_default()
}

#[rocket::async_trait]
impl Fairing for CrossSiteGuard {
    fn info(&self) -> Info {
        Info {
            name: "Cross-site form guard",
            kind: Kind::Request,
        }
    }

    async fn on_request(&self, request: &mut Request<'_>, _: &mut rocket::Data<'_>) {
        use rocket::http::Method;
        let changes_state = !matches!(
            request.method(),
            Method::Get | Method::Head | Method::Options
        );
        if !changes_state || request.uri().path().starts_with("/api/") || self.allowed(request) {
            return;
        }
        tracing::warn!(path = %request.uri().path(), "refused a cross-site form submission");
        request.set_method(Method::Get);
        request.set_uri(rocket::uri!(cross_site_refused));
    }
}

#[cfg(test)]
mod tests {
    use super::host_of;

    #[test]
    fn hosts_from_urls() {
        assert_eq!(host_of("https://games.example.com"), "games.example.com");
        assert_eq!(host_of("http://10.0.0.5:8080/admin?x=1"), "10.0.0.5:8080");
        assert_eq!(host_of("null"), "null");
    }
}
