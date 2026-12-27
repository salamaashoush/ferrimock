//! What a recording leaves out: a file of traffic is shared and committed, and whoever has
//! the credentials in it has the account.

use super::types::RecordedInteraction;
use serde_json::Value;

/// What stands for a secret.
pub(super) const REDACTED: &str = "[REDACTED]";

/// Take the credentials out of an interaction. Names and shapes stay, so that a client is
/// still given a token and a cookie, only not those.
pub(super) fn redact(interaction: &mut RecordedInteraction) {
    let request = &mut interaction.request;
    let form = is_form(&request.headers);
    redact_headers(&mut request.headers);
    if let Some(query) = &mut request.query {
        redact_pairs(query);
    }
    if let Some(body) = request.body.as_mut().filter(|_| !request.base64) {
        if form {
            redact_pairs(body);
        } else {
            redact_json(body);
        }
    }
    redact_headers(&mut interaction.response.headers);
    let response = &mut interaction.response;
    if !response.base64 {
        redact_json(&mut response.body);
        for (name, value) in &mut response.headers {
            if name.eq_ignore_ascii_case("content-length") {
                *value = response.body.len().to_string();
            }
        }
    }
}

fn is_form(headers: &[(String, String)]) -> bool {
    headers.iter().any(|(name, value)| {
        name.eq_ignore_ascii_case("content-type")
            && value.starts_with("application/x-www-form-urlencoded")
    })
}

/// Letters and digits only, so that `access_token`, `accessToken` and `Access-Token` are
/// the same.
fn plain(name: &str) -> String {
    name.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|letter| letter.to_ascii_lowercase())
        .collect()
}

fn is_secret(name: &str) -> bool {
    matches!(
        plain(name).as_str(),
        "password"
            | "passwd"
            | "passphrase"
            | "currentpassword"
            | "newpassword"
            | "oldpassword"
            | "secret"
            | "clientsecret"
            | "secretkey"
            | "secretaccesskey"
            | "privatekey"
            | "apikey"
            | "token"
            | "accesstoken"
            | "refreshtoken"
            | "idtoken"
            | "authtoken"
            | "sessiontoken"
            | "securitytoken"
            | "bearertoken"
            | "csrftoken"
            | "xsrftoken"
            | "authorization"
            | "clientassertion"
            | "codeverifier"
            | "otp"
            | "cvv"
            | "cvc"
    )
}

fn redact_headers(headers: &mut [(String, String)]) {
    for (name, value) in headers {
        match name.to_ascii_lowercase().as_str() {
            // The scheme says how a client is known, which is worth keeping.
            "authorization" | "proxy-authorization" => {
                *value = match value.split_once(' ') {
                    Some((scheme, _)) => format!("{scheme} {REDACTED}"),
                    None => REDACTED.to_owned(),
                };
            }
            "cookie" => {
                let cookies = value.split(';').map(|cookie| cookie_of(cookie.trim()));
                *value = cookies.collect::<Vec<_>>().join("; ");
            }
            "set-cookie" => {
                *value = match value.split_once(';') {
                    Some((cookie, attributes)) => format!("{};{attributes}", cookie_of(cookie)),
                    None => cookie_of(value),
                };
            }
            "x-api-key"
            | "api-key"
            | "x-auth-token"
            | "x-access-token"
            | "x-csrf-token"
            | "x-xsrf-token"
            | "x-amz-security-token"
            | "x-goog-api-key" => {
                REDACTED.clone_into(value);
            }
            _ => {}
        }
    }
}

fn cookie_of(cookie: &str) -> String {
    let name = cookie.split_once('=').map_or("", |(name, _)| name);
    format!("{name}={REDACTED}")
}

/// `a=1&token=x`, of a query or of a form. The other pairs stay as they were written.
fn redact_pairs(pairs: &mut String) {
    let secret = |pair: &str| {
        let name = pair.split_once('=')?.0;
        let known = form_urlencoded::parse(name.as_bytes()).next()?.0;
        is_secret(&known).then(|| format!("{name}=REDACTED"))
    };
    if pairs.split('&').any(|pair| secret(pair).is_some()) {
        let kept = pairs
            .split('&')
            .map(|pair| secret(pair).unwrap_or_else(|| pair.to_owned()));
        *pairs = kept.collect::<Vec<_>>().join("&");
    }
}

/// A body is written anew only where there was something in it.
fn redact_json(body: &mut String) {
    let Ok(mut value) = serde_json::from_str::<Value>(body) else {
        return;
    };
    if redact_value(&mut value) {
        *body = value.to_string();
    }
}

fn redact_value(value: &mut Value) -> bool {
    match value {
        Value::Object(fields) => fields.iter_mut().fold(false, |found, (name, value)| {
            let is_one = is_secret(name) && value.as_str().is_some_and(|text| !text.is_empty());
            if is_one {
                *value = REDACTED.into();
            }
            is_one || redact_value(value) || found
        }),
        // Each of them, also behind one that had something in it.
        Value::Array(items) => {
            let found = items
                .iter_mut()
                .filter_map(|item| redact_value(item).then_some(()));
            found.count() > 0
        }
        _ => false,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn credentials_go_and_the_rest_stays_as_it_was_written() {
        let mut query = "page=2&access_token=abc%3D&q=a%20b&empty".to_owned();
        redact_pairs(&mut query);
        assert_eq!(query, "page=2&access_token=REDACTED&q=a%20b&empty");

        let mut plain = r#"{ "id": 1,  "next_page_token": "x" }"#.to_owned();
        redact_json(&mut plain);
        assert_eq!(plain, r#"{ "id": 1,  "next_page_token": "x" }"#);

        let mut body =
            r#"{"z":1,"user":{"password":"p","name":"Ada"},"keys":[{"apiKey":"k"}],"token":""}"#
                .to_owned();
        redact_json(&mut body);
        assert_eq!(
            body,
            r#"{"z":1,"user":{"password":"[REDACTED]","name":"Ada"},"keys":[{"apiKey":"[REDACTED]"}],"token":""}"#
        );

        let mut headers = vec![
            ("Authorization".to_owned(), "Bearer abc".to_owned()),
            ("cookie".to_owned(), "sid=1; theme=dark".to_owned()),
            (
                "Set-Cookie".to_owned(),
                "sid=1; Path=/; HttpOnly".to_owned(),
            ),
            ("x-trace".to_owned(), "7".to_owned()),
        ];
        redact_headers(&mut headers);
        let values: Vec<&str> = headers.iter().map(|(_, value)| value.as_str()).collect();
        assert_eq!(
            values,
            [
                "Bearer [REDACTED]",
                "sid=[REDACTED]; theme=[REDACTED]",
                "sid=[REDACTED]; Path=/; HttpOnly",
                "7"
            ]
        );
    }
}
