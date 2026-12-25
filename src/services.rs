//! The services key-gate serves: each one's API origin and the place in a
//! request where its key goes.
//!
//! An app sends its request to key-gate with its pass in that place, exactly
//! where its library would put the real key. The gateway finds the pass there,
//! and after its checks puts the real key in the same place and sends the
//! request to the service's origin. Services may share a credential place;
//! the pass's app names its service, which must take its key in the place the
//! pass was found.
//!
//! To add a service, add one entry to [`services`]. When its key goes
//! somewhere no [`Credential`] variant covers (a query parameter, say), add a
//! variant; the compiler then lists every `match` to extend.

/// One service: its name in the store and the commands, its origin, and
/// where its key goes.
pub struct Service {
    /// The name used in `sudo key-gate set-key <service>` and in the store.
    pub name: &'static str,
    /// Scheme, host and optional port, such as `https://api.anthropic.com`.
    /// Only the test upstream uses `http`.
    pub origin: String,
    /// Where the key goes in a request.
    pub credential: Credential,
}

/// Where a service's key goes in a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Credential {
    /// The whole value of the named header, such as `x-api-key: <key>`.
    Header(&'static str),
    /// `Authorization: Bearer <key>`.
    Bearer,
}

/// A request's header list: names as the app sent them, values as raw bytes.
pub type Headers = Vec<(String, Vec<u8>)>;

impl Credential {
    /// Returns the value in this credential's place, if the request has one.
    /// The target is part of the signature for credentials that live in the
    /// query string; the current ones are all headers.
    pub fn find<'a>(&self, _target: &'a str, headers: &'a [(String, Vec<u8>)]) -> Option<&'a str> {
        match self {
            Credential::Header(name) => header(headers, name),
            Credential::Bearer => {
                let value = header(headers, "authorization")?;
                let (scheme, token) = value.split_once(' ')?;
                scheme
                    .eq_ignore_ascii_case("bearer")
                    .then(|| token.trim_start_matches(' '))
            }
        }
    }

    /// Puts `key` in this credential's place, removing every value the
    /// request had there.
    pub fn replace(&self, target: String, mut headers: Headers, key: &str) -> (String, Headers) {
        let (name, value) = match self {
            Credential::Header(name) => (*name, key.to_string()),
            Credential::Bearer => ("Authorization", format!("Bearer {key}")),
        };
        headers.retain(|(n, _)| !n.eq_ignore_ascii_case(name));
        headers.push((name.to_string(), value.into_bytes()));
        (target, headers)
    }
}

/// The first value of the named header, when it is text.
fn header<'a>(headers: &'a [(String, Vec<u8>)], name: &str) -> Option<&'a str> {
    let (_, value) = headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name))?;
    std::str::from_utf8(value).ok()
}

/// Every service key-gate serves.
pub fn services() -> Vec<Service> {
    vec![
        Service {
            name: "anthropic",
            origin: "https://api.anthropic.com".to_string(),
            credential: Credential::Header("x-api-key"),
        },
        Service {
            name: "deepseek",
            origin: "https://api.deepseek.com".to_string(),
            credential: Credential::Bearer,
        },
        Service {
            name: "openai",
            origin: "https://api.openai.com".to_string(),
            credential: Credential::Bearer,
        },
        Service {
            name: "parallel",
            origin: "https://mcp.parallel.ai".to_string(),
            credential: Credential::Bearer,
        },
    ]
}
