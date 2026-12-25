//! Bearer tokens issued by an external identity provider: JSON Web Tokens
//! signed with ES256 or RS256, checked against public keys in a private
//! local file. The provider is never contacted, so a key rotation needs a
//! new file and a restart. Group names in one claim map to grants.
use ring::{
    digest,
    signature::{
        ECDSA_P256_SHA256_FIXED, RSA_PKCS1_2048_8192_SHA256, RsaPublicKeyComponents,
        UnparsedPublicKey,
    },
};
use serde_json::{Map, Value};
use std::time::{SystemTime, UNIX_EPOCH};

const LEEWAY: u64 = 60;
const MAX_TOKEN: usize = 8192;

enum PublicKey {
    Ec(Vec<u8>),
    Rsa { n: Vec<u8>, e: Vec<u8> },
}

pub struct Provider {
    issuer: String,
    audience: String,
    claim: String,
    keys: Vec<(String, PublicKey)>,
    /// Group name and the grant fields it maps to, in file order.
    roles: Vec<(String, Vec<String>)>,
}

/// What a verified token proves.
pub struct Identity {
    /// Stable per issuer and subject, never equal to an auth file line.
    pub owner: usize,
    /// Matched group names, sorted.
    pub groups: Vec<String>,
    /// Grant fields of each matched group.
    pub grants: Vec<Vec<String>>,
    claims: Map<String, Value>,
}

impl Identity {
    /// A top-level string of the verified token.
    pub fn claim(&self, name: &str) -> Option<String> {
        self.claims.get(name)?.as_str().map(str::to_owned)
    }
}

pub enum Refusal {
    /// Not a valid token from this provider.
    Unauthenticated,
    /// Valid, but none of its groups maps to a grant.
    NoGrant,
}

pub fn base64url(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0);
    for c in text.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            _ => return None,
        };
        acc = acc << 6 | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    // Leftover bits must be zero padding of the last character.
    (bits < 6 && acc & ((1 << bits) - 1) == 0 && text.len() % 4 != 1).then_some(out)
}

fn text(map: &Map<String, Value>, key: &str, max: usize) -> Option<String> {
    let value = map.get(key)?.as_str()?;
    (!value.is_empty() && value.len() <= max).then(|| value.to_owned())
}

fn key(jwk: &Value) -> Option<(String, PublicKey)> {
    let jwk = jwk.as_object()?;
    // Public keys only. Other members a provider publishes are ignored.
    if ["d", "p", "q", "dp", "dq", "qi", "k"]
        .iter()
        .any(|k| jwk.contains_key(*k))
    {
        return None;
    }
    if jwk.get("use").is_some_and(|u| u != "sig") {
        return None;
    }
    let kid = text(jwk, "kid", 128)?;
    let (alg, key) = match jwk.get("kty")?.as_str()? {
        "EC" => {
            if jwk.get("crv")? != "P-256" {
                return None;
            }
            let x = base64url(jwk.get("x")?.as_str()?)?;
            let y = base64url(jwk.get("y")?.as_str()?)?;
            if x.len() != 32 || y.len() != 32 {
                return None;
            }
            ("ES256", PublicKey::Ec([&[4u8][..], &x, &y].concat()))
        }
        "RSA" => {
            let n = base64url(jwk.get("n")?.as_str()?)?;
            let e = base64url(jwk.get("e")?.as_str()?)?;
            let bits = n.len() * 8 - n.first().map_or(8, |b| b.leading_zeros() as usize);
            if !(2048..=8192).contains(&bits) || e.is_empty() || e.len() > 4 {
                return None;
            }
            ("RS256", PublicKey::Rsa { n, e })
        }
        _ => return None,
    };
    if jwk.get("alg").is_some_and(|a| a != alg) {
        return None;
    }
    Some((kid, key))
}

impl Provider {
    /// `grant` checks one group's grant fields with the auth file grammar.
    pub fn parse(source: &str, grant: impl Fn(&[&str]) -> bool) -> Option<Self> {
        let value: Value = serde_json::from_str(source).ok()?;
        let map = value.as_object()?;
        const FIELDS: [&str; 5] = ["issuer", "audience", "claim", "keys", "roles"];
        if map.keys().any(|k| !FIELDS.contains(&k.as_str())) {
            return None;
        }
        let issuer = text(map, "issuer", 256)?;
        let audience = text(map, "audience", 256)?;
        let claim = match map.get("claim") {
            None => "groups".to_owned(),
            Some(_) => text(map, "claim", 64)?,
        };
        let jwks = map.get("keys")?.as_array()?;
        if jwks.is_empty() || jwks.len() > 16 {
            return None;
        }
        let mut keys: Vec<(String, PublicKey)> = Vec::new();
        for jwk in jwks {
            let (kid, key) = key(jwk)?;
            if keys.iter().any(|(k, _)| *k == kid) {
                return None;
            }
            keys.push((kid, key));
        }
        let groups = map.get("roles")?.as_object()?;
        if groups.is_empty() || groups.len() > 64 {
            return None;
        }
        let mut roles = Vec::new();
        for (group, fields) in groups {
            let fields: Vec<String> = fields
                .as_str()?
                .split_ascii_whitespace()
                .map(str::to_owned)
                .collect();
            let borrowed: Vec<&str> = fields.iter().map(String::as_str).collect();
            if group.is_empty() || group.len() > 128 || fields.is_empty() || !grant(&borrowed) {
                return None;
            }
            roles.push((group.clone(), fields));
        }
        Some(Self {
            issuer,
            audience,
            claim,
            keys,
            roles,
        })
    }

    pub fn verify(&self, token: &str) -> Result<Identity, Refusal> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| Refusal::Unauthenticated)?
            .as_secs();
        self.check(token, now)
            .ok_or(Refusal::Unauthenticated)?
            .ok_or(Refusal::NoGrant)
    }

    fn check(&self, token: &str, now: u64) -> Option<Option<Identity>> {
        if token.len() > MAX_TOKEN {
            return None;
        }
        let mut parts = token.split('.');
        let (Some(head), Some(body), Some(sig), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return None;
        };
        let header: Value = serde_json::from_slice(&base64url(head)?).ok()?;
        let header = header.as_object()?;
        // Keys come from the file only. Extensions this check does not know are refused.
        if ["crit", "jku", "jwk", "x5u", "x5c"]
            .iter()
            .any(|k| header.contains_key(*k))
            || header.get("typ").is_some_and(|t| {
                !t.as_str().is_some_and(|t| {
                    t.eq_ignore_ascii_case("JWT") || t.eq_ignore_ascii_case("at+jwt")
                })
            })
        {
            return None;
        }
        let kid = header.get("kid")?.as_str()?;
        let (_, key) = self.keys.iter().find(|(k, _)| k == kid)?;
        let signed = &token.as_bytes()[..head.len() + 1 + body.len()];
        let signature = base64url(sig)?;
        let valid = match (header.get("alg")?.as_str()?, key) {
            ("ES256", PublicKey::Ec(point)) => {
                UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, point)
                    .verify(signed, &signature)
                    .is_ok()
            }
            ("RS256", PublicKey::Rsa { n, e }) => RsaPublicKeyComponents { n, e }
                .verify(&RSA_PKCS1_2048_8192_SHA256, signed, &signature)
                .is_ok(),
            _ => false,
        };
        if !valid {
            return None;
        }
        let claims: Value = serde_json::from_slice(&base64url(body)?).ok()?;
        let claims = claims.as_object()?;
        if claims.get("iss")?.as_str()? != self.issuer {
            return None;
        }
        let audience = match claims.get("aud")? {
            Value::String(one) => *one == self.audience,
            Value::Array(many) => many.iter().any(|a| *a == *self.audience),
            _ => false,
        };
        let exp = claims.get("exp")?.as_u64()?;
        let early = claims
            .get("nbf")
            .map(|n| n.as_u64().is_none_or(|n| n > now + LEEWAY))
            .unwrap_or(false);
        if !audience || exp + LEEWAY <= now || early {
            return None;
        }
        let subject = claims.get("sub")?.as_str()?;
        if subject.is_empty() || subject.len() > 256 {
            return None;
        }
        let names: Vec<&str> = match claims.get(&self.claim) {
            None => vec![],
            Some(Value::String(one)) => vec![one],
            Some(Value::Array(many)) => many.iter().map(Value::as_str).collect::<Option<_>>()?,
            Some(_) => return None,
        };
        let mut groups = Vec::new();
        let mut grants = Vec::new();
        for (group, fields) in &self.roles {
            if names.contains(&group.as_str()) {
                groups.push(group.clone());
                grants.push(fields.clone());
            }
        }
        if groups.is_empty() {
            return Some(None);
        }
        groups.sort();
        let digest = digest::digest(
            &digest::SHA256,
            format!("{}\0{subject}", self.issuer).as_bytes(),
        );
        let mut first = [0u8; 8];
        first.copy_from_slice(&digest.as_ref()[..8]);
        let owner = (u64::from_be_bytes(first) | 1 << 63) as usize;
        Some(Some(Identity {
            owner,
            groups,
            grants,
            claims: claims.clone(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::base64url;

    #[test]
    fn decodes_unpadded_base64url_strictly() {
        assert_eq!(base64url("").unwrap(), b"");
        assert_eq!(base64url("Zg").unwrap(), b"f");
        assert_eq!(base64url("Zm8").unwrap(), b"fo");
        assert_eq!(base64url("Zm9v").unwrap(), b"foo");
        assert_eq!(base64url("-_8").unwrap(), [0xfb, 0xff]);
        for bad in ["Zg==", "Z", "Zh", "Zm+v", "Zm/v", "Zm9v\n"] {
            assert!(base64url(bad).is_none(), "{bad}");
        }
    }
}
