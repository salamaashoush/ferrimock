//! Internet and networking generators

use super::rng::rng;
use fake::Fake;
use fake::faker::internet::en::*;
use rand::RngExt;
use rand::seq::IndexedRandom;

/// Generate a random URL, of a [domain](fake_domain) that belongs to nobody
pub fn fake_url() -> String {
    format!("https://{}/{}", fake_domain(), super::text::fake_slug())
}

/// Generate a random domain name under those that are kept for examples (RFC 2606)
pub fn fake_domain() -> String {
    let name = super::text::slug_stems().choose(&mut rng()).copied();
    let parent = ["example.com", "example.net", "example.org"]
        .choose(&mut rng())
        .copied();
    format!(
        "{}.{}",
        name.unwrap_or("www"),
        parent.unwrap_or("example.com")
    )
}

/// Generate a random IPv4 address
pub fn fake_ipv4() -> String {
    // A host's own: neither this network, loopback, link-local, multicast nor reserved.
    let first = loop {
        let first = rng().random_range(1..=223_u8);
        if first != 127 && first != 169 {
            break first;
        }
    };
    let [second, third] = [(); 2].map(|()| rng().random_range(0..=255_u8));
    format!("{first}.{second}.{third}.{}", rng().random_range(1..=254))
}

/// Generate a random IPv6 address of the range for documentation (RFC 3849)
pub fn fake_ipv6() -> String {
    let mut segments = [(); 8].map(|()| rng().random::<u16>());
    segments[0] = 0x2001;
    segments[1] = 0x0db8;
    std::net::Ipv6Addr::from(segments).to_string()
}

/// Generate a random MAC address
pub fn fake_mac_address() -> String {
    MACAddress().fake_with_rng(&mut rng())
}

/// Generate a random user agent string
pub fn fake_user_agent() -> String {
    fake_user_agent_modern()
}

/// Generate a random color hex code
pub fn fake_color() -> String {
    format!("#{:06x}", rng().random_range(0..=0x00FF_FFFF))
}

/// Generate a pagination URL with page parameter
pub fn fake_pagination_url() -> String {
    let page = rng().random_range(1..=100);
    let limit = rng().random_range(10..=50);
    format!("https://api.example.com/v1/items?page={page}&limit={limit}")
}

/// Generate a pagination URL with offset parameter
pub fn fake_pagination_url_offset() -> String {
    let offset = rng().random_range(0..=1000);
    let limit = rng().random_range(10..=50);
    format!("https://api.example.com/v1/items?offset={offset}&limit={limit}")
}

/// Generate a search/filter URL with query parameters
pub fn fake_search_url() -> String {
    let filters = ["status=active", "type=user", "sort=desc", "filter=new"];
    let filter = filters.choose(&mut rng()).copied();
    format!(
        "https://api.example.com/v1/search?q={}&{}",
        super::text::fake_word(),
        filter.unwrap_or("status=active")
    )
}

/// Generate a file download URL
pub fn fake_file_download_url() -> String {
    let file_id = super::rng::uuid_v4().to_string().replace('-', "");
    let token = super::rng::uuid_v4().to_string().replace('-', "");
    let expires = super::datetime::anchor().as_second() + 3600;
    format!(
        "https://cdn.example.com/files/{}/download?token={}&expires={}",
        file_id.get(..16).unwrap_or(&file_id),
        token.get(..32).unwrap_or(&token),
        expires
    )
}

/// Generate a versioned API endpoint URL
pub fn fake_api_url() -> String {
    let version = rng().random_range(1..=3);
    let resources = ["users", "documents", "files", "projects", "tasks"];
    let resource = resources.choose(&mut rng()).copied().unwrap_or("users");
    let id = rng().random_range(1..=10000);
    format!("https://api.example.com/v{version}/{resource}/{id}")
}

/// Generate a webhook callback URL
pub fn fake_webhook_url() -> String {
    let event_types = [
        "payment",
        "user.created",
        "document.signed",
        "file.uploaded",
    ];
    let event = event_types.choose(&mut rng()).copied().unwrap_or("payment");
    format!("https://webhooks.example.com/callbacks/{event}")
}

/// Generate a relative API endpoint path
pub fn fake_api_endpoint() -> String {
    let version = rng().random_range(1..=3);
    let resources = ["users", "documents", "files", "projects", "tasks", "teams"];
    let resource = resources.choose(&mut rng()).copied().unwrap_or("users");
    let id = super::rng::uuid_v4().to_string();
    format!("/api/v{version}/{resource}/{id}")
}

/// Generate a REST resource path
pub fn fake_resource_path() -> String {
    let resources = ["users", "posts", "comments", "files", "projects"];
    let resource = resources.choose(&mut rng()).copied().unwrap_or("users");
    let id = rng().random_range(1..=10000);
    format!("/{resource}/{id}")
}

/// Generate the user agent of a browser of today
pub fn fake_user_agent_modern() -> String {
    const WINDOWS: &str = "Windows NT 10.0; Win64; x64";
    const MAC: &str = "Macintosh; Intel Mac OS X 10_15_7";
    const LINUX: &str = "X11; Linux x86_64";

    let system = [WINDOWS, MAC, LINUX].choose(&mut rng()).copied();
    let system = system.unwrap_or(WINDOWS);
    let version = rng().random_range(130..=143);
    let chrome = format!(
        "Mozilla/5.0 ({system}) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/{version}.0.0.0 Safari/537.36"
    );
    match rng().random_range(0..4) {
        0 | 1 => chrome,
        2 => format!("{chrome} Edg/{version}.0.0.0"),
        _ => format!(
            "Mozilla/5.0 ({MAC}) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.{} Safari/605.1.15",
            rng().random_range(0..=6)
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_fake_url() {
        let url = fake_url();
        assert!(url.starts_with("https://"));
    }

    #[test]
    fn test_fake_domain() {
        let domain = fake_domain();
        assert!(!domain.is_empty());
    }

    #[test]
    fn test_fake_ipv4() {
        let ip = fake_ipv4();
        assert_eq!(ip.split('.').count(), 4);
    }

    #[test]
    fn test_fake_ipv6() {
        let ip = fake_ipv6();
        assert!(ip.contains(':'));
    }

    #[test]
    fn test_fake_mac_address() {
        let mac = fake_mac_address();
        assert!(!mac.is_empty());
    }

    #[test]
    fn test_fake_user_agent() {
        let ua = fake_user_agent();
        assert!(!ua.is_empty());
    }

    #[test]
    fn test_fake_color() {
        let color = fake_color();
        assert!(color.starts_with('#'));
        assert_eq!(color.len(), 7);
    }

    #[test]
    fn test_fake_pagination_url() {
        let url = fake_pagination_url();
        assert!(url.contains("page="));
        assert!(url.contains("limit="));
        assert!(url.starts_with("https://"));
    }

    #[test]
    fn test_fake_api_endpoint() {
        let endpoint = fake_api_endpoint();
        assert!(endpoint.starts_with("/api/v"));
        assert!(endpoint.split('/').count() >= 4);
    }

    #[test]
    fn test_fake_user_agent_modern() {
        let ua = fake_user_agent_modern();
        assert!(ua.contains("Mozilla"));
        assert!(ua.contains("AppleWebKit"));
    }
}
