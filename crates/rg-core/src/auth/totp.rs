//! TOTP 2FA service — Time-based One-Time Password (RFC 6238).

use crate::error::{CoreContext, CoreError, CoreResult};
use qrcode::QrCode;
use totp_rs::Secret;

/// Generate a new TOTP secret. Returns (secret_string, otpauth_url, qr_text).
pub fn generate_secret(username: &str, issuer: &str) -> CoreResult<(String, String, String)> {
    let totp = totp_rs::Builder::new()
        .with_account_name(username)
        .with_issuer(Some(issuer))
        .build()
        .map_err(|e| CoreError::internal(format!("TOTP config error: {}", e)))?;
    let secret_str = totp.secret().to_base32();
    let url = totp
        .to_url()
        .map_err(|e| CoreError::internal(format!("TOTP URL error: {}", e)))?;

    let qr = QrCode::new(&url).context("QR code generation failed")?;
    let qr_text = qr
        .render::<qrcode::render::unicode::Dense1x2>()
        .dark_color(qrcode::render::unicode::Dense1x2::Dark)
        .light_color(qrcode::render::unicode::Dense1x2::Light)
        .build();

    Ok((secret_str, url, qr_text))
}

/// Verify a TOTP code for a given secret.
pub fn verify_code(secret_str: &str, code: &str) -> CoreResult<bool> {
    let secret = Secret::try_from_base32(secret_str)
        .unwrap_or_else(|_| Secret::new(secret_str.as_bytes().to_vec().into_boxed_slice()));

    let totp = totp_rs::Builder::new()
        .with_secret(secret)
        .build()
        .map_err(|e| CoreError::internal(format!("TOTP parse error: {}", e)))?;

    Ok(totp.check_current(code).is_some())
}

/// Generate QR code as SVG for web display.
pub fn generate_qr_svg(otpauth_url: &str) -> String {
    let qr = match QrCode::new(otpauth_url) {
        Ok(qr) => qr,
        Err(_) => return String::new(),
    };

    let size = 200;
    let module_count = qr.width() as f64;
    let padding = 4.0f64;
    let total_modules = module_count + 2.0 * padding;
    let scale = (size as f64) / total_modules;
    let offset = scale * padding;

    let mut svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {size} {size}" width="{size}" height="{size}">"#,
        size = size
    );
    svg.push_str(&format!(
        r#"<rect width="{size}" height="{size}" fill="white"/>"#,
        size = size
    ));

    // qrcode v0.14: to_colors() returns Vec<Color>
    let colors = qr.to_colors();
    let width = qr.width();
    for (idx, color) in colors.iter().enumerate() {
        if *color != qrcode::Color::Light {
            let x = idx % width;
            let y = idx / width;
            let rx = (offset + x as f64 * scale).ceil();
            let ry = (offset + y as f64 * scale).ceil();
            svg.push_str(&format!(
                r#"<rect x="{}" y="{}" width="{}" height="{}" fill="black"/>"#,
                rx,
                ry,
                scale.ceil(),
                scale.ceil()
            ));
        }
    }

    svg.push_str("</svg>");
    svg
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_generate_secret() {
        let (secret, url, _qr) = generate_secret("testuser", "IronForge").unwrap();
        assert!(!secret.is_empty());
        let code = totp_rs::Totp::from_url(&url)
            .unwrap()
            .generate_current()
            .to_string();
        assert!(verify_code(&secret, &code).unwrap());
    }
}
