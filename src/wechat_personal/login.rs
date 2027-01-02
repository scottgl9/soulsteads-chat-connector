//! Tencent iLink self-binding. Keep QR content and confirmation codes private.
use super::{PersonalWeChat, field, headers, response};
use crate::{Error, http};
use serde_json::json;
use std::time::Duration;

const ORIGIN: &str = "https://ilinkai.weixin.qq.com";

pub(super) fn origin(url: &str) -> Result<&str, Error> {
    let url = url.strip_suffix('/').unwrap_or(url);
    let host = url.strip_prefix("https://").ok_or(Error::Configuration)?;
    for suffix in [".weixin.qq.com", ".wechat.com"] {
        if let Some(label) = host.strip_suffix(suffix)
            && (label == "ilinkai"
                || label.strip_prefix("idc-").is_some_and(|id| {
                    (1..=4).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit())
                }))
        {
            return Ok(url);
        }
    }
    Err(Error::Configuration)
}

/// One self-bind attempt. Render only in the initiating user's trusted UI.
pub struct Pairing {
    client: reqwest::Client,
    origin: String,
    code: String,
    svg: String,
    terminal: String,
    pin: bool,
    finished: bool,
}

#[non_exhaustive]
pub enum Status {
    Waiting,
    Scanned,
    PinRequired,
    Expired,
    AlreadyBound,
    Connected(PersonalWeChat),
}

impl Pairing {
    pub async fn begin() -> Result<Self, Error> {
        Self::request(ORIGIN).await
    }

    pub(super) async fn request(origin: &str) -> Result<Self, Error> {
        let client = http::client(Duration::from_secs(40))?;
        let req = client
            .post(format!("{origin}/ilink/bot/get_bot_qrcode"))
            .query(&[("bot_type", "3")]);
        let body = response(
            headers(req, true).json(&json!({"local_token_list":[]})),
            false,
        )
        .await?;
        let content = field(&body, "qrcode_img_content")?;
        let qr = qrcode::QrCode::new(content.as_bytes()).map_err(|_| Error::Payload)?;
        use qrcode::render::unicode::Dense1x2;
        let terminal = qr
            .render::<Dense1x2>()
            .dark_color(Dense1x2::Light)
            .light_color(Dense1x2::Dark)
            .build();
        let svg = qr
            .render::<qrcode::render::svg::Color>()
            .min_dimensions(256, 256)
            .build();
        Ok(Self {
            client,
            origin: origin.into(),
            code: field(&body, "qrcode")?.into(),
            svg,
            terminal,
            pin: false,
            finished: false,
        })
    }

    /// A short-lived QR image. Do not save it to logs or a public asset store.
    pub fn qr_svg(&self) -> &str {
        &self.svg
    }

    /// QR image for a private dark terminal with a light foreground.
    pub fn qr_terminal(&self) -> &str {
        &self.terminal
    }

    /// Perform one long poll. Only supply a PIN immediately after PinRequired.
    pub async fn poll(&mut self, pin: Option<&str>) -> Result<Status, Error> {
        if self.finished || self.pin != pin.is_some() {
            return Err(Error::Configuration);
        }
        let mut req = self
            .client
            .get(format!("{}/ilink/bot/get_qrcode_status", self.origin))
            .query(&[("qrcode", &self.code)]);
        if let Some(digits) = pin {
            if !(1..=12).contains(&digits.len()) || !digits.bytes().all(|b| b.is_ascii_digit()) {
                return Err(Error::Configuration);
            }
            req = req.query(&[("verify_code", digits)]);
        }
        // Never resubmit a PIN on a later poll without a fresh challenge.
        self.pin = false;
        let v = response(headers(req, false), false).await?;
        let state = field(&v, "status")?;
        match state {
            "wait" => Ok(Status::Waiting),
            "scaned" => Ok(Status::Scanned),
            "scaned_but_redirect" => {
                self.origin = origin(&format!("https://{}", field(&v, "redirect_host")?))?.into();
                Ok(Status::Scanned)
            }
            "need_verifycode" | "confirmed_but_need_verifycode" => {
                self.pin = true;
                Ok(Status::PinRequired)
            }
            "expired" | "verify_code_blocked" | "binded_redirect" | "confirmed" => {
                self.finished = true;
                self.code.clear();
                self.svg.clear();
                self.terminal.clear();
                match state {
                    "binded_redirect" => Ok(Status::AlreadyBound),
                    "confirmed" => Ok(Status::Connected(PersonalWeChat::restore(
                        field(&v, "ilink_bot_id")?,
                        field(&v, "ilink_user_id")?,
                        field(&v, "baseurl")?,
                        field(&v, "bot_token")?,
                    )?)),
                    _ => Ok(Status::Expired),
                }
            }
            _ => Err(Error::Payload),
        }
    }
}
