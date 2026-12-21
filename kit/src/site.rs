//! Website apps: a bundle whose `plopp.json` has `website` shows that website in place of its own pages. The
//! domains say which addresses stay in the app's tab; they are not a network filter (frames, pictures and
//! scripts of a page load as in a browser).
use serde::{Deserialize, Serialize};
use url::{Host, Url};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WebsiteDecl {
    /// The start page, `https://…` or `http://…`.
    pub url: String,
    /// Each entry stands for the domain and its subdomains. The host of `url` is always in, also when it is not here.
    #[serde(default)]
    pub domains: Vec<String>,
}

/// A domain of the list: lowercase labels of a-z, 0-9 and '-' split by '.' (an international name in its `xn--` form).
pub fn valid_domain(domain: &str) -> bool {
    domain.len() <= 253
        && domain.split('.').all(|l| {
            !l.is_empty()
                && l.len() <= 63
                && !l.starts_with('-')
                && !l.ends_with('-')
                && l.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        })
}

/// The start page as a URL: only `http://` and `https://`, and no user name or password in it.
pub fn start_url(text: &str) -> Option<Url> {
    if !(text.starts_with("https://") || text.starts_with("http://")) || text.contains(|c: char| c.is_whitespace() || c == '\\') {
        return None;
    }
    let url = Url::parse(text).ok()?;
    (url.username().is_empty() && url.password().is_none() && !text[text.find("//")? + 2..].split(['/', '?', '#']).next()?.contains('@')).then_some(url)
}

impl WebsiteDecl {
    /// Why this is not a website that Plopp can show.
    pub fn check(&self) -> Result<(), String> {
        if start_url(&self.url).is_none() {
            return Err(format!("the website url \"{}\" is not an https:// or http:// address", self.url));
        }
        match self.domains.iter().find(|d| !valid_domain(d)) {
            Some(d) => Err(format!("\"{d}\" is not a domain (use lowercase, without https:// and without *, e.g. example.com)")),
            None => Ok(()),
        }
    }

    /// Whether `url` stays in the app's tab. `more`: the domains that the user allowed.
    pub fn allows(&self, url: &str, more: &[String]) -> bool {
        let (Some(start), Ok(url)) = (start_url(&self.url), Url::parse(url)) else { return false };
        let Some(host) = url.host() else { return false };
        // Without https only local addresses, and all of them when the website itself has none.
        let scheme = url.scheme() == "https" || (url.scheme() == "http" && (start.scheme() == "http" || is_local(&host)));
        scheme && (start.host().as_ref() == Some(&host) || self.domains.iter().chain(more).any(|d| covers(d, &host)))
    }
}

/// `domain` is the host, or the host is a subdomain of it. A domain without a dot (`localhost`, `com`) and an IP
/// address stand only for themselves.
fn covers(domain: &str, host: &Host<&str>) -> bool {
    match host {
        Host::Domain(h) => *h == domain || (domain.contains('.') && h.strip_suffix(domain).is_some_and(|rest| rest.ends_with('.'))),
        Host::Ipv4(ip) => ip.to_string() == domain,
        Host::Ipv6(_) => false,
    }
}

/// Addresses that often have no certificate: this Mac, the local network by name or IP address, Tailscale.
fn is_local(host: &Host<&str>) -> bool {
    match host {
        Host::Domain(h) => !h.contains('.') || h.ends_with(".localhost") || h.ends_with(".ts.net"),
        Host::Ipv4(_) | Host::Ipv6(_) => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn site(url: &str, domains: &[&str]) -> WebsiteDecl {
        WebsiteDecl { url: url.into(), domains: domains.iter().map(|d| d.to_string()).collect() }
    }

    #[test]
    fn a_domain_and_its_subdomains_stay() {
        let s = site("https://www.example.com/start", &["example.com"]);
        for ok in ["https://example.com/", "https://app.example.com/a?b#c", "https://a.b.example.com", "https://EXAMPLE.com/", "https://example.com:8443/"] {
            assert!(s.allows(ok, &[]), "{ok}");
        }
    }

    #[test]
    fn look_alikes_and_other_schemes_do_not_stay() {
        let s = site("https://example.com/", &["example.com"]);
        for bad in [
            "https://evilexample.com/", "https://example.com.evil.com/", "https://evil.com/example.com", "https://example.com@evil.example/",
            "https://evil.com\\@example.com/", "https://exаmple.com/", "http://example.com/", "file:///example.com", "javascript:example.com",
            "data:text/html,example.com", "tauri://example.com/", "about:blank", "", "example.com",
        ] {
            assert!(!s.allows(bad, &[]), "{bad}");
        }
    }

    #[test]
    fn the_start_host_is_always_in_without_its_subdomains() {
        let s = site("https://app.example.com/", &[]);
        assert!(s.allows("https://app.example.com/x", &[]));
        assert!(!s.allows("https://example.com/", &[]) && !s.allows("https://a.app.example.com/", &[]));
    }

    #[test]
    fn the_domains_of_the_user_count_too() {
        let s = site("https://linear.app/", &[]);
        assert!(!s.allows("https://login.github.com/", &[]));
        assert!(s.allows("https://login.github.com/", &["github.com".into()]));
    }

    #[test]
    fn a_top_level_domain_does_not_open_everything() {
        assert!(!site("https://example.com/", &["com"]).allows("https://evil.com/", &[]));
        assert!(!site("http://localhost/", &["localhost"]).allows("https://evil.localhost/", &[]));
    }

    #[test]
    fn http_is_for_local_addresses_and_websites_that_have_no_https() {
        let s = site("https://example.com/", &["localhost", "10.0.0.5", "nas", "mini.tail1.ts.net"]);
        for ok in ["http://localhost:3000/", "http://10.0.0.5/", "http://nas/", "http://mini.tail1.ts.net/"] {
            assert!(s.allows(ok, &[]), "{ok}");
        }
        assert!(!s.allows("http://10.0.0.6/", &[]));
        assert!(site("http://old.example.com/", &["example.com"]).allows("http://example.com/", &[]));
        assert!(site("http://[::1]:3000/", &[]).allows("http://[::1]:4000/", &[]));
    }

    #[test]
    fn an_international_name_is_compared_in_its_ascii_form() {
        let s = site("https://münchen.de/", &["xn--mnchen-3ya.de"]);
        assert!(s.check().is_ok());
        assert!(s.allows("https://www.münchen.de/", &[]) && s.allows("https://www.xn--mnchen-3ya.de/", &[]));
    }

    #[test]
    fn bad_addresses_and_domains_are_named() {
        for url in ["", "example.com", "ftp://example.com/", "file:///etc/passwd", "javascript:alert(1)", "https://", "https://me@example.com/", "https://me:pw@example.com/", "https://@example.com/", "https://exa mple.com/", "HTTPS://example.com/"] {
            assert!(site(url, &[]).check().unwrap_err().contains("website url"), "{url}");
        }
        for d in ["", "*.example.com", "https://example.com", "Example.com", ".example.com", "example.com.", "example..com", "-a.com", "a_b.com", "example.com/x", "example.com:80", "münchen.de"] {
            assert!(site("https://example.com/", &[d]).check().unwrap_err().contains("is not a domain"), "{d}");
        }
    }
}
