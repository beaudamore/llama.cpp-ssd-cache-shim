//! The deletion oracle: asks Open WebUI whether a chat still exists. Fails closed.
use crate::config::Cfg;
use crate::httpclient::SHORT_TIMEOUT;

pub struct OpenWebui {
    client: reqwest::Client,
    url: String,
    key: String,
}

impl OpenWebui {
    pub fn new(cfg: &Cfg, client: reqwest::Client) -> OpenWebui {
        OpenWebui { client, url: cfg.openwebui_url.clone(), key: cfg.openwebui_api_key.clone() }
    }

    pub fn configured(&self) -> bool {
        !self.url.is_empty() && !self.key.is_empty()
    }

    async fn get(&self, path: &str) -> Result<u16, String> {
        let resp = self
            .client
            .get(format!("{}{}", self.url, path))
            .bearer_auth(&self.key)
            .header("Accept", "application/json")
            .timeout(SHORT_TIMEOUT)
            .send()
            .await
            .map_err(|e| format!("Open WebUI request failed: {e}"))?;
        Ok(resp.status().as_u16())
    }

    /// Canary before a sweep: the chat list answers 200 only to a valid key. A bad key answers 401 everywhere,
    /// which would otherwise look like every chat had been deleted.
    pub async fn key_valid(&self) -> Result<bool, String> {
        Ok(self.get("/api/v1/chats/?page=1").await? == 200)
    }

    /// Open WebUI answers 401 (not 404) for a chat that does not exist or that the key's user may not read; a plain
    /// 404 only comes from a wrong URL. With the key verified by the canary, both mean the file can go.
    pub async fn chat_exists(&self, chat_id: &str) -> Result<bool, String> {
        match self.get(&format!("/api/v1/chats/{}", quote(chat_id))).await? {
            200 => Ok(true),
            401 | 404 => Ok(false),
            st => Err(format!("Open WebUI returned {st} for chat {chat_id}; not deleting")),
        }
    }
}

/// Percent-encoding with the same safe set as Python's urllib.parse.quote: letters, digits, `_.-~` and `/`.
fn quote(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || b"_.-~/".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::quote;

    #[test]
    fn quote_matches_urllib() {
        assert_eq!(quote("3f2a-b_c.d~e"), "3f2a-b_c.d~e");
        assert_eq!(quote("a b?c#d"), "a%20b%3Fc%23d");
        assert_eq!(quote("é"), "%C3%A9");
    }
}
