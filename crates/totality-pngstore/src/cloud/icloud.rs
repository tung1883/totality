/// iCloud Photos provider with Apple SRP6a authentication.
///
/// Auth flow ported from pyicloud:
///   1. SRP init  → server sends B, salt, iterations, protocol
///   2. SRP math  → compute M1 (client proof)
///   3. SRP complete → server validates; may require 2FA (HTTP 409)
///   4. 2FA verify  → POST securitycode, then trust
///   5. accountLogin → get webservice URLs including photos endpoint
///
/// Session is persisted to `session_path` as JSON so re-auth is not needed
/// every run.
use super::PhotoProvider;
use totality_core::{Error, Result};
use num_bigint::BigUint;
use pbkdf2::pbkdf2_hmac;
use rand::RngCore;
use reqwest::blocking::{Client, ClientBuilder};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::str::FromStr;

// ── SRP constants (RFC 3526 group 14, 2048-bit) ───────────────────────────────

const N_HEX: &str = concat!(
    "FFFFFFFFFFFFFFFFC90FDAA22168C234C4C6628B80DC1CD1",
    "29024E088A67CC74020BBEA63B139B22514A08798E3404DD",
    "EF9519B3CD3A431B302B0A6DF25F14374FE1356D6D51C245",
    "E485B576625E7EC6F44C42E9A637ED6B0BFF5CB6F406B7ED",
    "EE386BFB5A899FA5AE9F24117C4B1FE649286651ECE45B3D",
    "C2007CB8A163BF0598DA48361C55D39A69163FA8FD24CF5F",
    "83655D23DCA3AD961C62F356208552BB9ED52907709696",
    "6D670C354E4ABC9804F1746C08CA18217C32905E462E36CE",
    "3BE39E772C180E86039B2783A2EC07A28FB5C55DF06F4C52",
    "C9DE2BCBF6955817183995497CEA956AE515D22618",
    "98FA051015728E5A8AACAA68FFFFFFFFFFFFFFFF"
);

// Apple auth headers
const WIDGET_KEY: &str = "d39ba9916b7251055b22c7f910e2ea796ee65e98";

fn srp_n() -> BigUint {
    let hex = N_HEX.replace('\n', "").replace(' ', "");
    BigUint::from_bytes_be(&hex::decode(&hex).expect("N hex"))
}

fn pad_to_len(n: &BigUint, len: usize) -> Vec<u8> {
    let mut b = n.to_bytes_be();
    while b.len() < len { b.insert(0, 0); }
    b
}

fn srp_k(n: &BigUint) -> [u8; 32] {
    let n_len = (n.bits() as usize + 7) / 8;
    let n_bytes = pad_to_len(n, n_len);
    let g = BigUint::from(2u32);
    let g_bytes = pad_to_len(&g, n_len);
    let mut h = Sha256::new();
    h.update(&n_bytes);
    h.update(&g_bytes);
    h.finalize().into()
}

// ── Session persistence ───────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct IcloudSession {
    photos_url: Option<String>,
    /// Raw "Cookie: ..." header value for subsequent requests
    cookie_header: Option<String>,
    /// X-Apple-ID-Session-Id header
    session_id: Option<String>,
    /// scnt header
    scnt: Option<String>,
    /// Two-step verification trust token
    trust_token: Option<String>,
}

impl IcloudSession {
    fn load(path: &Path) -> Self {
        std::fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    fn save(&self, path: &Path) {
        if let Ok(j) = serde_json::to_vec(self) {
            let _ = std::fs::write(path, j);
        }
    }

    fn is_valid(&self) -> bool {
        self.photos_url.is_some() && self.cookie_header.is_some()
    }
}

// ── SRP6a computation ─────────────────────────────────────────────────────────

struct SrpClient {
    email: String,
    password: String,
    n: BigUint,
    g: BigUint,
    a_priv: BigUint,
    a_pub: BigUint,
}

impl SrpClient {
    fn new(email: &str, password: &str) -> Self {
        let n = srp_n();
        let g = BigUint::from(2u32);
        let mut rng = rand::thread_rng();
        let mut a_bytes = vec![0u8; 32];
        rng.fill_bytes(&mut a_bytes);
        let a_priv = BigUint::from_bytes_be(&a_bytes);
        let a_pub = g.modpow(&a_priv, &n);
        Self { email: email.to_string(), password: password.to_string(), n, g, a_priv, a_pub }
    }

    fn a_pub_hex(&self) -> String {
        hex::encode(self.a_pub.to_bytes_be())
    }

    fn compute_m1(
        &self,
        b_hex: &str,
        salt_hex: &str,
        iterations: u32,
        protocol: &str,
    ) -> Result<String> {
        let n_len = (self.n.bits() as usize + 7) / 8;

        let b_bytes =
            hex::decode(b_hex).map_err(|e| Error::apfs(format!("srp B hex: {e}")))?;
        let b = BigUint::from_bytes_be(&b_bytes);

        let salt_bytes =
            hex::decode(salt_hex).map_err(|e| Error::apfs(format!("srp salt hex: {e}")))?;

        // Compute x (private key derived from password)
        let x_bytes: [u8; 32] = if protocol == "s2k_fo" {
            let pass_hash: [u8; 32] = Sha256::digest(self.password.as_bytes()).into();
            let mut out = [0u8; 32];
            pbkdf2_hmac::<Sha256>(&pass_hash, &salt_bytes, iterations, &mut out);
            out
        } else {
            // s2k: hash email:password first
            let combined = format!("{}:{}", self.email, self.password);
            let pass_hash: [u8; 32] = Sha256::digest(combined.as_bytes()).into();
            let mut out = [0u8; 32];
            pbkdf2_hmac::<Sha256>(&pass_hash, &salt_bytes, iterations, &mut out);
            out
        };
        let x = BigUint::from_bytes_be(&x_bytes);

        // u = SHA256(pad(A) || pad(B))
        let a_padded = pad_to_len(&self.a_pub, n_len);
        let b_padded = pad_to_len(&b, n_len);
        let mut h = Sha256::new();
        h.update(&a_padded);
        h.update(&b_padded);
        let u_bytes: [u8; 32] = h.finalize().into();
        let u = BigUint::from_bytes_be(&u_bytes);

        // k
        let k_bytes = srp_k(&self.n);
        let k = BigUint::from_bytes_be(&k_bytes);

        // S = (B - k * g^x mod N)^(a + u*x) mod N
        let gx = self.g.modpow(&x, &self.n);
        let kgx = (&k * &gx) % &self.n;
        // Handle subtraction: (B + N - k*g^x) % N to avoid underflow
        let s_base = (&b + &self.n - &kgx) % &self.n;
        let exp = &self.a_priv + &u * &x;
        let s = s_base.modpow(&exp, &self.n);
        let s_padded = pad_to_len(&s, n_len);

        // K = SHA256(S)
        let k_session: [u8; 32] = Sha256::digest(&s_padded).into();

        // M1 = SHA256( (SHA256(N) XOR SHA256(g)) || SHA256(email) || salt || pad(A) || pad(B) || K )
        let hn: [u8; 32] = Sha256::digest(&pad_to_len(&self.n, n_len)).into();
        let hg: [u8; 32] = Sha256::digest(&pad_to_len(&self.g, n_len)).into();
        let xor: Vec<u8> = hn.iter().zip(hg.iter()).map(|(a, b)| a ^ b).collect();

        let h_email: [u8; 32] = Sha256::digest(self.email.as_bytes()).into();

        let mut m1_input = Vec::new();
        m1_input.extend_from_slice(&xor);
        m1_input.extend_from_slice(&h_email);
        m1_input.extend_from_slice(&salt_bytes);
        m1_input.extend_from_slice(&a_padded);
        m1_input.extend_from_slice(&b_padded);
        m1_input.extend_from_slice(&k_session);

        let m1: [u8; 32] = Sha256::digest(&m1_input).into();
        Ok(hex::encode(m1))
    }
}

// ── Provider ─────────────────────────────────────────────────────────────────

pub struct IcloudPhotosProvider {
    apple_id: String,
    password: String,
    session_path: PathBuf,
    client: Client,
}

impl IcloudPhotosProvider {
    pub fn new(apple_id: &str, password: &str, session_path: &str) -> Self {
        let client = ClientBuilder::new()
            .cookie_store(true)
            .build()
            .unwrap_or_default();
        Self {
            apple_id: apple_id.to_string(),
            password: password.to_string(),
            session_path: PathBuf::from(session_path),
            client,
        }
    }

    fn apple_headers() -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert("X-Apple-Widget-Key", HeaderValue::from_static(WIDGET_KEY));
        h.insert("X-Apple-OAuth-Client-Id", HeaderValue::from_static(WIDGET_KEY));
        h.insert("Origin", HeaderValue::from_static("https://www.icloud.com"));
        h.insert("Referer", HeaderValue::from_static("https://www.icloud.com/"));
        h
    }

    /// Perform full SRP login. Returns session on success.
    /// If 2FA is needed, returns `Err` with message "2fa_required:{session_id}:{scnt}".
    pub fn login(&self) -> Result<IcloudSession> {
        let srp = SrpClient::new(&self.apple_id, &self.password);

        // ── Step 1: SRP init ─────────────────────────────────────────────────
        let init_resp = self
            .client
            .post("https://idmsa.apple.com/appleauth/auth/signin/init")
            .headers(Self::apple_headers())
            .json(&serde_json::json!({
                "a": srp.a_pub_hex(),
                "accountName": self.apple_id,
                "protocols": ["s2k", "s2k_fo"]
            }))
            .send()
            .map_err(|e| Error::apfs(format!("icloud srp init: {e}")))?;

        let init_json: serde_json::Value = init_resp
            .json()
            .map_err(|e| Error::apfs(format!("icloud srp init json: {e}")))?;

        let b = init_json["b"]
            .as_str()
            .ok_or_else(|| Error::apfs("icloud srp init: missing b"))?;
        let c = init_json["c"]
            .as_str()
            .ok_or_else(|| Error::apfs("icloud srp init: missing c"))?;
        let salt = init_json["salt"]
            .as_str()
            .ok_or_else(|| Error::apfs("icloud srp init: missing salt"))?;
        let iterations = init_json["iteration"]
            .as_u64()
            .unwrap_or(20000) as u32;
        let protocol = init_json["protocol"]
            .as_str()
            .unwrap_or("s2k");

        let m1 = srp.compute_m1(b, salt, iterations, protocol)?;

        // ── Step 2: SRP complete ─────────────────────────────────────────────
        let complete_resp = self
            .client
            .post("https://idmsa.apple.com/appleauth/auth/signin/complete")
            .headers(Self::apple_headers())
            .json(&serde_json::json!({
                "accountName": self.apple_id,
                "c": c,
                "m1": m1,
                "rememberMe": false
            }))
            .send()
            .map_err(|e| Error::apfs(format!("icloud srp complete: {e}")))?;

        let status = complete_resp.status();

        // Extract session headers before consuming response
        let session_id = complete_resp
            .headers()
            .get("X-Apple-ID-Session-Id")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string());
        let scnt = complete_resp
            .headers()
            .get("scnt")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string());

        if status.as_u16() == 409 {
            // 2FA required
            let sid = session_id.unwrap_or_default();
            let sc = scnt.unwrap_or_default();
            return Err(Error::apfs(format!("2fa_required:{sid}:{sc}")));
        }

        if !status.is_success() {
            return Err(Error::apfs(format!("icloud srp complete: HTTP {status}")));
        }

        // Extract cookies from the cookie jar (via response headers for persistence)
        let cookie_val = complete_resp
            .headers()
            .get("set-cookie")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string());

        // ── Step 3: accountLogin ─────────────────────────────────────────────
        let acct_resp = self
            .client
            .get("https://setup.icloud.com/setup/ws/1/accountLogin")
            .headers(Self::apple_headers())
            .send()
            .map_err(|e| Error::apfs(format!("icloud accountLogin: {e}")))?;

        let acct_json: serde_json::Value = acct_resp
            .json()
            .map_err(|e| Error::apfs(format!("icloud accountLogin json: {e}")))?;

        let photos_url = acct_json["webservices"]["ckdatabasews"]["url"]
            .as_str()
            .or_else(|| acct_json["webservices"]["photos"]["url"].as_str())
            .map(|s| format!("{s}/database/1/com.apple.photos.cloud/production/private"))
            .ok_or_else(|| Error::apfs("icloud accountLogin: no photos URL"))?;

        let session = IcloudSession {
            photos_url: Some(photos_url),
            cookie_header: cookie_val,
            session_id,
            scnt,
            trust_token: None,
        };
        session.save(&self.session_path);
        Ok(session)
    }

    /// Verify 2FA code and complete login.
    pub fn verify_2fa(&self, code: &str, session_id: &str, scnt: &str) -> Result<IcloudSession> {
        let mut headers = Self::apple_headers();
        headers.insert(
            HeaderName::from_str("X-Apple-ID-Session-Id").unwrap(),
            HeaderValue::from_str(session_id).map_err(|e| Error::apfs(e.to_string()))?,
        );
        headers.insert(
            HeaderName::from_str("scnt").unwrap(),
            HeaderValue::from_str(scnt).map_err(|e| Error::apfs(e.to_string()))?,
        );

        // Verify the security code
        let verify_resp = self
            .client
            .post("https://idmsa.apple.com/appleauth/auth/verify/trusteddevice/securitycode")
            .headers(headers.clone())
            .json(&serde_json::json!({
                "securityCode": { "code": code }
            }))
            .send()
            .map_err(|e| Error::apfs(format!("icloud 2fa verify: {e}")))?;

        if !verify_resp.status().is_success() {
            return Err(Error::apfs(format!("icloud 2fa verify: HTTP {}", verify_resp.status())));
        }

        // Trust this device
        let _ = self
            .client
            .post("https://idmsa.apple.com/appleauth/auth/2sv/trust")
            .headers(headers)
            .send();

        // Now get account login
        let acct_resp = self
            .client
            .get("https://setup.icloud.com/setup/ws/1/accountLogin")
            .headers(Self::apple_headers())
            .send()
            .map_err(|e| Error::apfs(format!("icloud accountLogin: {e}")))?;

        let acct_json: serde_json::Value = acct_resp
            .json()
            .map_err(|e| Error::apfs(format!("icloud accountLogin json: {e}")))?;

        let photos_url = acct_json["webservices"]["ckdatabasews"]["url"]
            .as_str()
            .or_else(|| acct_json["webservices"]["photos"]["url"].as_str())
            .map(|s| format!("{s}/database/1/com.apple.photos.cloud/production/private"))
            .ok_or_else(|| Error::apfs("icloud accountLogin: no photos URL"))?;

        let session = IcloudSession {
            photos_url: Some(photos_url),
            cookie_header: None,
            session_id: Some(session_id.to_string()),
            scnt: Some(scnt.to_string()),
            trust_token: None,
        };
        session.save(&self.session_path);
        Ok(session)
    }

    fn session(&self) -> Result<IcloudSession> {
        let sess = IcloudSession::load(&self.session_path);
        if sess.is_valid() {
            return Ok(sess);
        }
        self.login()
    }

    fn photos_url(&self) -> Result<String> {
        self.session()?
            .photos_url
            .ok_or_else(|| Error::apfs("icloud: no photos URL in session"))
    }
}

impl PhotoProvider for IcloudPhotosProvider {
    fn name(&self) -> &'static str { "icloud" }

    fn upload(&self, png_bytes: &[u8], photo_name: &str) -> Result<String> {
        let base = self.photos_url()?;

        // Step 1: upload the raw bytes
        let upload_url = format!("{base}/records/upload");
        let up_resp = self
            .client
            .post(&upload_url)
            .header("Content-Type", "image/png")
            .header("X-CloudKit-ContainerID", "com.apple.photos.cloud")
            .header("X-CloudKit-Environment", "production")
            .body(png_bytes.to_vec())
            .send()
            .map_err(|e| Error::apfs(format!("icloud upload: {e}")))?;

        if !up_resp.status().is_success() {
            return Err(Error::apfs(format!("icloud upload: HTTP {}", up_resp.status())));
        }

        let up_json: serde_json::Value = up_resp
            .json()
            .map_err(|e| Error::apfs(format!("icloud upload json: {e}")))?;

        // Extract upload receipt from response
        let receipt = up_json["singleFile"]["receipt"]
            .as_str()
            .or_else(|| up_json["receipt"].as_str())
            .ok_or_else(|| Error::apfs("icloud upload: no receipt"))?
            .to_string();
        let checksum = up_json["singleFile"]["referenceChecksum"]
            .as_str()
            .unwrap_or("")
            .to_string();

        // Step 2: create a CloudKit record linking the upload
        let record_name = format!("{photo_name}_{}", &checksum[..8.min(checksum.len())]);
        let modify_url = format!("{base}/records/modify");
        let modify_resp = self
            .client
            .post(&modify_url)
            .header("Content-Type", "application/json")
            .json(&serde_json::json!({
                "operations": [{
                    "operationType": "create",
                    "record": {
                        "recordType": "CPLAsset",
                        "recordName": record_name,
                        "fields": {
                            "resOriginalRes": {
                                "value": {
                                    "receipt": receipt,
                                    "referenceChecksum": checksum,
                                    "size": png_bytes.len(),
                                    "fileType": "public.png",
                                    "downloadURL": ""
                                },
                                "type": "ASSETID"
                            }
                        }
                    }
                }],
                "zoneID": { "zoneName": "PrimarySync" }
            }))
            .send()
            .map_err(|e| Error::apfs(format!("icloud modify: {e}")))?;

        if !modify_resp.status().is_success() {
            return Err(Error::apfs(format!("icloud modify: HTTP {}", modify_resp.status())));
        }

        Ok(record_name)
    }

    fn download(&self, id: &str) -> Result<Vec<u8>> {
        let base = self.photos_url()?;

        // Look up the record to get the download URL
        let lookup_url = format!("{base}/records/lookup");
        let resp = self
            .client
            .post(&lookup_url)
            .header("Content-Type", "application/json")
            .json(&serde_json::json!({
                "records": [{ "recordName": id }],
                "zoneID": { "zoneName": "PrimarySync" }
            }))
            .send()
            .map_err(|e| Error::apfs(format!("icloud lookup: {e}")))?;

        let json: serde_json::Value = resp
            .json()
            .map_err(|e| Error::apfs(format!("icloud lookup json: {e}")))?;

        let download_url = json["records"][0]["fields"]["resOriginalRes"]["value"]["downloadURL"]
            .as_str()
            .ok_or_else(|| Error::apfs("icloud download: no downloadURL in record"))?
            .to_string();

        let bytes = self
            .client
            .get(&download_url)
            .send()
            .map_err(|e| Error::apfs(format!("icloud download: {e}")))?
            .bytes()
            .map_err(|e| Error::apfs(format!("icloud download read: {e}")))?;

        Ok(bytes.to_vec())
    }

    fn delete(&self, id: &str) -> Result<()> {
        let base = self.photos_url()?;

        let modify_url = format!("{base}/records/modify");
        let resp = self
            .client
            .post(&modify_url)
            .header("Content-Type", "application/json")
            .json(&serde_json::json!({
                "operations": [{
                    "operationType": "forceDelete",
                    "record": { "recordName": id }
                }],
                "zoneID": { "zoneName": "PrimarySync" }
            }))
            .send()
            .map_err(|e| Error::apfs(format!("icloud delete: {e}")))?;

        if !resp.status().is_success() {
            return Err(Error::apfs(format!("icloud delete: HTTP {}", resp.status())));
        }

        Ok(())
    }
}
