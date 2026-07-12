use aes_gcm::{
    Aes256Gcm, Nonce, Tag,
    aead::{AeadInPlace, KeyInit},
};
use anyhow::{Context, Result, anyhow, bail};
use base64::{Engine, engine::general_purpose};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};

const MAGIC: &[u8; 4] = b"CQUD";
const VERSION: u8 = 1;
const HEADER_LEN: usize = 28;
const TAG_LEN: usize = 16;
pub const MAX_PACKET_LEN: usize = 512;
pub const KIND_SNAPSHOT: u8 = 1;
pub const KIND_REQUEST: u8 = 2;
pub const KIND_NO_SNAPSHOT: u8 = 3;

#[derive(Clone)]
pub struct Crypto {
    key: [u8; 32],
    key_id: [u8; 8],
}

pub struct DecodedPacket {
    pub kind: u8,
    plaintext: Vec<u8>,
}

impl DecodedPacket {
    pub fn payload<T: DeserializeOwned>(&self) -> Result<T> {
        serde_json::from_slice(&self.plaintext).context("invalid UDP payload JSON")
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SnapshotPayload {
    pub sid: u32,
    pub seq: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply: Option<u64>,
    pub sent: i64,
    pub stale: bool,
    pub h5: QuotaPayload,
    pub week: QuotaPayload,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct QuotaPayload {
    pub remain: f32,
    pub reset: i64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct RequestPayload {
    pub sid: u32,
    pub seq: u64,
    pub rid: u64,
    pub sent: i64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct NoSnapshotPayload {
    pub reply: u64,
    pub retry_after: u32,
}

impl Crypto {
    pub fn from_app_key(value: &str) -> Result<Self> {
        let encoded = value.strip_prefix("base64url:").unwrap_or(value).trim();
        if encoded.is_empty() {
            bail!("UDP app_key is empty");
        }
        let bytes = general_purpose::URL_SAFE_NO_PAD
            .decode(encoded)
            .or_else(|_| general_purpose::URL_SAFE.decode(encoded))
            .context("UDP app_key is not valid Base64URL")?;
        let key: [u8; 32] = bytes
            .try_into()
            .map_err(|_| anyhow!("UDP app_key must decode to exactly 32 bytes"))?;

        let mut digest = Sha256::new();
        digest.update(b"usage-listener/key-id/v1");
        digest.update(key);
        let hash = digest.finalize();
        let mut key_id = [0_u8; 8];
        key_id.copy_from_slice(&hash[..8]);
        Ok(Self { key, key_id })
    }

    pub fn key_id_hex(&self) -> String {
        self.key_id
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    pub fn encode<T: Serialize>(&self, kind: u8, payload: &T) -> Result<Vec<u8>> {
        let mut nonce = [0_u8; 12];
        getrandom::fill(&mut nonce).map_err(|error| anyhow!("OS random source failed: {error}"))?;
        self.encode_with_nonce(kind, payload, nonce)
    }

    fn encode_with_nonce<T: Serialize>(
        &self,
        kind: u8,
        payload: &T,
        nonce: [u8; 12],
    ) -> Result<Vec<u8>> {
        if !matches!(kind, KIND_SNAPSHOT | KIND_REQUEST | KIND_NO_SNAPSHOT) {
            bail!("unsupported UDP packet kind {kind}");
        }
        let mut ciphertext = serde_json::to_vec(payload)?;
        if HEADER_LEN + ciphertext.len() + TAG_LEN > MAX_PACKET_LEN {
            bail!("UDP payload exceeds {MAX_PACKET_LEN} bytes");
        }

        let mut packet = Vec::with_capacity(HEADER_LEN + ciphertext.len() + TAG_LEN);
        packet.extend_from_slice(MAGIC);
        packet.push(VERSION);
        packet.push(kind);
        packet.extend_from_slice(&self.key_id);
        packet.extend_from_slice(&nonce);
        packet.extend_from_slice(&(ciphertext.len() as u16).to_be_bytes());

        let cipher = Aes256Gcm::new_from_slice(&self.key).expect("AES-256 key length is fixed");
        let tag = cipher
            .encrypt_in_place_detached(Nonce::from_slice(&nonce), &packet, &mut ciphertext)
            .map_err(|_| anyhow!("UDP payload encryption failed"))?;
        packet.extend_from_slice(&ciphertext);
        packet.extend_from_slice(&tag);
        Ok(packet)
    }

    pub fn decode(&self, packet: &[u8]) -> Result<DecodedPacket> {
        if !(HEADER_LEN + TAG_LEN..=MAX_PACKET_LEN).contains(&packet.len()) {
            bail!("invalid UDP packet length");
        }
        if &packet[..4] != MAGIC || packet[4] != VERSION {
            bail!("unknown UDP protocol");
        }
        let kind = packet[5];
        if !matches!(kind, KIND_SNAPSHOT | KIND_REQUEST | KIND_NO_SNAPSHOT) {
            bail!("unsupported UDP packet kind");
        }
        if packet[6..14] != self.key_id {
            bail!("UDP key_id mismatch");
        }

        let mut nonce = [0_u8; 12];
        nonce.copy_from_slice(&packet[14..26]);
        let ciphertext_len = u16::from_be_bytes([packet[26], packet[27]]) as usize;
        if HEADER_LEN + ciphertext_len + TAG_LEN != packet.len() {
            bail!("invalid UDP ciphertext length");
        }
        let mut plaintext = packet[HEADER_LEN..HEADER_LEN + ciphertext_len].to_vec();
        let tag = Tag::from_slice(&packet[HEADER_LEN + ciphertext_len..]);
        let cipher = Aes256Gcm::new_from_slice(&self.key).expect("AES-256 key length is fixed");
        cipher
            .decrypt_in_place_detached(
                Nonce::from_slice(&nonce),
                &packet[..HEADER_LEN],
                &mut plaintext,
                tag,
            )
            .map_err(|_| anyhow!("UDP authentication failed"))?;
        Ok(DecodedPacket { kind, plaintext })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn crypto() -> Crypto {
        let encoded = general_purpose::URL_SAFE_NO_PAD.encode([7_u8; 32]);
        Crypto::from_app_key(&encoded).unwrap()
    }

    #[test]
    fn encrypted_packet_round_trips_and_detects_tampering() {
        let crypto = crypto();
        let request = RequestPayload {
            sid: 1,
            seq: 2,
            rid: 3,
            sent: 4,
        };
        let packet = crypto
            .encode_with_nonce(KIND_REQUEST, &request, [9_u8; 12])
            .unwrap();
        let decoded = crypto.decode(&packet).unwrap();
        let actual: RequestPayload = decoded.payload().unwrap();
        assert_eq!(actual.rid, 3);

        let mut tampered = packet;
        tampered[30] ^= 1;
        assert!(crypto.decode(&tampered).is_err());
    }

    #[test]
    fn rejects_wrong_key() {
        let packet = crypto()
            .encode(
                KIND_NO_SNAPSHOT,
                &NoSnapshotPayload {
                    reply: 1,
                    retry_after: 5,
                },
            )
            .unwrap();
        let other =
            Crypto::from_app_key(&general_purpose::URL_SAFE_NO_PAD.encode([8_u8; 32])).unwrap();
        assert!(other.decode(&packet).is_err());
    }
}
