//! Local, opt-in receipts from remote runners. No prompts or responses on disk.
use crate::common::{cursor_key, read_new_lines};
use serde::{Deserialize, Serialize};
use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};
use tokencup_model::{
    Harness, ModelResult, SessionMeta, SyncStats, TokenCounts, UsageEvent, UsageSink, UsageSource,
};

pub const DIRECTORY: &str = "remote-usage";

fn is_false(v: &bool) -> bool {
    !*v
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub session: String,
    pub request: String,
    pub model: String,
    pub at_ms: i64,
    pub tokens: TokenCounts,
    pub caller: Option<String>,
    pub failed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WireReceipt {
    session: String,
    request: String,
    model: String,
    at_ms: i64,
    tokens: TokenCounts,
    caller: Option<String>,
    failed: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    retracted: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    auto_seq: bool,
}

thread_local! {
    static AUTO_SEQ_STAGING: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
}

fn clear_auto_seq_staging() {
    AUTO_SEQ_STAGING.with(|cell| cell.borrow_mut().clear());
}

fn note_auto_seq_event(event_id: &str, auto_seq: bool) {
    AUTO_SEQ_STAGING.with(|cell| {
        let mut set = cell.borrow_mut();
        if auto_seq {
            set.insert(event_id.to_owned());
        } else {
            set.remove(event_id);
        }
    });
}

/// Consumes and returns `true` when `RemoteSource` on this thread ingested `event_id` from a
/// receipt whose request key was authoritatively marked by the parser as `auto_seq`.
pub fn consume_auto_seq_event(event_id: &str) -> bool {
    AUTO_SEQ_STAGING.with(|cell| cell.borrow_mut().remove(event_id))
}

pub fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 160
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._:".contains(&b))
}

fn valid_counts(t: TokenCounts) -> bool {
    [
        t.input,
        t.output,
        t.cache_read,
        t.cache_write,
        t.cache_write_1h,
    ]
    .iter()
    .all(|n| *n <= i64::MAX as u64 / 5)
        && t.total() > 0
        && t.reasoning <= t.output
}

fn valid_envelope(
    at_ms: i64,
    session: &str,
    request: &str,
    caller: Option<&str>,
    model: &str,
) -> bool {
    (1..253402300800000).contains(&at_ms)
        && identifier(session)
        && identifier(request)
        && caller.is_none_or(identifier)
        && !model.is_empty()
        && model.len() <= 160
        && model.split('/').all(identifier)
}

impl Receipt {
    pub fn valid(&self) -> bool {
        valid_counts(self.tokens)
            && valid_envelope(
                self.at_ms,
                &self.session,
                &self.request,
                self.caller.as_deref(),
                &self.model,
            )
    }
}

impl WireReceipt {
    fn valid(&self) -> bool {
        let counts_ok = if self.retracted {
            self.tokens == TokenCounts::default()
        } else {
            valid_counts(self.tokens)
        };
        counts_ok
            && valid_envelope(
                self.at_ms,
                &self.session,
                &self.request,
                self.caller.as_deref(),
                &self.model,
            )
    }
}

/// Pure-Rust FIPS 180-4 SHA-256 so `tokencup-collector` needs no extra crate dependencies.
pub fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let rem = (data.len() + 1) % 64;
    let pad_zeros = if rem <= 56 { 56 - rem } else { 120 - rem };
    let total = data.len() + 1 + pad_zeros + 8;
    let mut block = [0u8; 64];
    let mut offset = 0usize;
    while offset < total {
        for (i, slot) in block.iter_mut().enumerate() {
            let pos = offset + i;
            *slot = if pos < data.len() {
                data[pos]
            } else if pos == data.len() {
                0x80
            } else if pos >= total - 8 {
                bit_len.to_be_bytes()[pos - (total - 8)]
            } else {
                0
            };
        }
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        for (dst, add) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *dst = dst.wrapping_add(add);
        }
        offset += 64;
    }
    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn push_hex(out: &mut String, bytes: &[u8]) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
}

fn safe_alnum_prefix(raw: &str, max_chars: usize) -> String {
    let mut p = String::with_capacity(max_chars.min(raw.len()));
    for b in raw.bytes() {
        if p.len() >= max_chars {
            break;
        }
        if b.is_ascii_alphanumeric() || b == b'-' {
            p.push(b as char);
        }
    }
    if p.is_empty() {
        p.push('x');
    }
    p
}

/// Collision-free (injective) mapping from any non-empty UTF-8 string into `identifier()`'s
/// `[A-Za-z0-9-._:]` alphabet (`<= 160` bytes).
pub fn encode_id(raw: &str) -> Option<String> {
    if raw.is_empty() || raw.bytes().any(|b| b == 0 || b == b'\n' || b == b'\r') {
        return None;
    }
    if raw.len() <= 140
        && identifier(raw)
        && !raw.starts_with("_e_")
        && !raw.starts_with("_h_")
        && !raw.contains("._")
    {
        return Some(raw.to_owned());
    }
    let mut escaped = String::with_capacity(3 + raw.len() * 2);
    escaped.push_str("_e_");
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || b == b'-' {
            escaped.push(b as char);
        } else {
            escaped.push('_');
            push_hex(&mut escaped, &[b]);
        }
    }
    if escaped.len() <= 160 {
        return Some(escaped);
    }
    let digest = sha256_bytes(raw.as_bytes());
    let prefix = safe_alnum_prefix(raw, 48);
    let mut hashed = String::with_capacity(6 + prefix.len() + 64);
    hashed.push_str("_h_s_");
    hashed.push_str(&prefix);
    hashed.push('_');
    push_hex(&mut hashed, &digest);
    Some(hashed)
}

/// Inverse of `encode_id` for pass-through and `_e_` lossless encodings (`None` for `_h_s_` hashes).
pub fn decode_id(encoded: &str) -> Option<String> {
    if encoded.is_empty() || encoded.starts_with("_h_") {
        return None;
    }
    let Some(rest) = encoded.strip_prefix("_e_") else {
        return Some(encoded.to_owned());
    };
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'_' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = (bytes[i + 1] as char).to_digit(16)?;
            let lo = (bytes[i + 2] as char).to_digit(16)?;
            out.push(((hi << 4) | lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Collision-free composite identifier joining 2+ non-empty parts with the reserved `._` delimiter.
pub fn encode_composite(parts: &[&str]) -> Option<String> {
    if parts.is_empty() {
        return None;
    }
    if parts.len() == 1 {
        return encode_id(parts[0]);
    }
    let mut encoded_parts = Vec::with_capacity(parts.len());
    for &p in parts {
        encoded_parts.push(encode_id(p)?);
    }
    let joined = encoded_parts.join("._");
    if joined.len() <= 160 && !joined.starts_with("_h_") {
        return Some(joined);
    }
    let mut tuple_bytes = Vec::new();
    for &p in parts {
        tuple_bytes.extend_from_slice(&(p.len() as u32).to_le_bytes());
        tuple_bytes.extend_from_slice(p.as_bytes());
    }
    let digest = sha256_bytes(&tuple_bytes);
    let prefix = safe_alnum_prefix(parts[0], 32);
    let mut hashed = String::with_capacity(6 + prefix.len() + 64);
    hashed.push_str("_h_c_");
    hashed.push_str(&prefix);
    hashed.push('_');
    push_hex(&mut hashed, &digest);
    Some(hashed)
}

fn hash_request_tuple(parts: &[&str]) -> String {
    let mut tuple_bytes = Vec::new();
    for &p in parts {
        tuple_bytes.extend_from_slice(&(p.len() as u32).to_le_bytes());
        tuple_bytes.extend_from_slice(p.as_bytes());
    }
    let digest = sha256_bytes(&tuple_bytes);
    let prefix = safe_alnum_prefix(parts.first().copied().unwrap_or(""), 32);
    let mut hashed = String::with_capacity(6 + prefix.len() + 64);
    hashed.push_str("_h_c_");
    hashed.push_str(&prefix);
    hashed.push('_');
    push_hex(&mut hashed, &digest);
    hashed
}

/// Collision-free encoding for explicit request IDs.
/// Unlike `encode_id`, this never passes raw `:` through unchanged so that explicit request IDs
/// and auto-generated `<run_id>:<seq>` keys occupy strictly disjoint namespaces.
pub fn encode_request_id(raw: &str) -> Option<String> {
    if raw.is_empty() || raw.bytes().any(|b| b == 0 || b == b'\n' || b == b'\r') {
        return None;
    }
    if raw.len() <= 140
        && identifier(raw)
        && !raw.starts_with("_e_")
        && !raw.starts_with("_h_")
        && !raw.contains("._")
        && !raw.contains(':')
    {
        return Some(raw.to_owned());
    }
    let mut escaped = String::with_capacity(3 + raw.len() * 2);
    escaped.push_str("_e_");
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || b == b'-' {
            escaped.push(b as char);
        } else {
            escaped.push('_');
            push_hex(&mut escaped, &[b]);
        }
    }
    if escaped.len() <= 160 {
        return Some(escaped);
    }
    let digest = sha256_bytes(raw.as_bytes());
    let prefix = safe_alnum_prefix(raw, 48);
    let mut hashed = String::with_capacity(6 + prefix.len() + 64);
    hashed.push_str("_h_s_");
    hashed.push_str(&prefix);
    hashed.push('_');
    push_hex(&mut hashed, &digest);
    Some(hashed)
}

/// Collision-free composite encoding for explicit request-ID parts (no raw `:`).
pub fn encode_request_composite(parts: &[&str]) -> Option<String> {
    if parts.is_empty() {
        return None;
    }
    if parts.len() == 1 {
        return encode_request_id(parts[0]);
    }
    let mut encoded_parts = Vec::with_capacity(parts.len());
    for &p in parts {
        encoded_parts.push(encode_request_id(p)?);
    }
    if encoded_parts.iter().any(|p| p.starts_with("_h_")) {
        return Some(hash_request_tuple(parts));
    }
    let joined = encoded_parts.join("._");
    if joined.len() <= 160 && !joined.starts_with("_h_") {
        return Some(joined);
    }
    Some(hash_request_tuple(parts))
}

/// Join two already-encoded request-ID parts without double-encoding either side.
pub fn join_already_encoded_two(left: &str, right: &str) -> Option<String> {
    if left.is_empty() || right.is_empty() {
        return None;
    }
    if !left.starts_with("_h_") && !right.starts_with("_h_") {
        let joined = format!("{left}._{right}");
        if joined.len() <= 160 && !joined.starts_with("_h_") {
            return Some(joined);
        }
    }
    Some(hash_request_tuple(&[left, right]))
}

/// Compose an already-encoded turn ID (explicit or auto) with a raw or normalized model name,
/// avoiding double-encoding of `encoded_turn_id` and keeping the model suffix free of raw `:`.
pub fn compose_turn_and_model(encoded_turn_id: &str, raw_or_clean_model: &str) -> Option<String> {
    let enc_model = encode_request_id(raw_or_clean_model)?;
    join_already_encoded_two(encoded_turn_id, &enc_model)
}

/// Canonicalize an explicit request string that may contain unescaped `:` (e.g. from direct
/// `RemoteSource::append` callers or pre-v2 7-field JSONL lines during same-batch collision defense).
pub fn canonicalize_explicit_request(req: &str) -> String {
    if !req.contains(':') {
        return req.to_owned();
    }
    if let Some((left, right)) = req.split_once("._") {
        let enc_left = if left.starts_with("_e_") || left.starts_with("_h_") {
            Some(left.to_owned())
        } else {
            encode_request_id(left)
        };
        let enc_right = if right.starts_with("_e_") || right.starts_with("_h_") {
            Some(right.to_owned())
        } else {
            encode_request_id(right)
        };
        if let (Some(l), Some(r)) = (enc_left, enc_right) {
            if let Some(joined) = join_already_encoded_two(&l, &r) {
                return joined;
            }
        }
    }
    if !req.starts_with("_e_") && !req.starts_with("_h_") {
        return encode_request_id(req).unwrap_or_else(|| req.to_owned());
    }
    req.to_owned()
}

fn strip_context_suffix(id: &str) -> &str {
    if let Some((base, rest)) = id.strip_suffix(']').and_then(|s| s.rsplit_once('[')) {
        let digits = rest.strip_suffix(['k', 'm', 'K', 'M']).unwrap_or(rest);
        if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
            return base.trim();
        }
    }
    id
}

/// Normalize provider model tags (`[1m]`, `custom-*:`) while preserving distinct model identities
/// without lossy character replacement or truncation collisions.
pub fn encode_model(raw: &str) -> Option<String> {
    if raw.bytes().any(|b| b == 0 || b == b'\n' || b == b'\r') {
        return None;
    }
    let mut s = strip_context_suffix(raw.trim());
    if let Some((prefix, rest)) = s.split_once(':') {
        if prefix.starts_with("custom-") && !rest.trim().is_empty() {
            s = strip_context_suffix(rest.trim());
        }
    }
    if s.is_empty()
        || matches!(
            s.to_ascii_lowercase().as_str(),
            "unknown" | "<synthetic>" | "agent-loop" | "null" | "none"
        )
    {
        return None;
    }
    if !s.starts_with('/') && !s.ends_with('/') && !s.contains("//") && s.contains('/') {
        let mut segs = Vec::new();
        for seg in s.split('/') {
            segs.push(encode_id(seg)?);
        }
        let joined = segs.join("/");
        if joined.len() <= 160 && joined.split('/').all(identifier) {
            return Some(joined);
        }
    }
    encode_id(s)
}

// ============================================================================
// O(1) Incremental Per-Turn Linked Claude Session Index (`remote-usage/claude.idx`)
// Magic `TCRI0003`: O(1) per-turn delta nodes -> linear O(T) space (no O(T^2) growth).
// Automatically upgrades legacy `TCRI0002` or older/corrupt index files in one streaming pass.
// ============================================================================

const IDX_MAGIC: [u8; 8] = *b"TCRI0003";
const IDX_HEADER_LEN: u64 = 64;
const IDX_MIN_BUCKETS: usize = 4_096; // 32 KiB initial table for low-latency fresh creation
const IDX_MAX_BUCKETS: usize = 262_144; // 2 MiB table -> O(1) even at 500,000+ sessions
const MAX_OTHER_SESSION_HOPS: u64 = 16;

const fn idx_data_start(bucket_count: u32) -> u64 {
    IDX_HEADER_LEN + (bucket_count as u64) * 8
}

const KIND_TURN_NODE: u8 = 1;
const KIND_LEDGER_SNAPSHOT: u8 = 2;
const KIND_REBUILT_RECEIPT: u8 = 3;
const REC_HDR_LEN: usize = 36;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexMetrics {
    pub bytes_read: u64,
    #[serde(default)]
    pub bytes_written: u64,
    pub jsonl_lines_parsed: u64,
    pub bucket_hops: u64,
    pub rebuilt: bool,
}

#[derive(Clone, Copy, Debug)]
struct IdxHeader {
    indexed_len: u64,
    tail_hash: u64,
    bucket_count: u32,
    record_count: u32,
    data_len: u64,
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn fnv1a64_seeded(mut h: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn fnv1a32_triple(hdr_prefix: &[u8], session: &[u8], payload: &[u8]) -> u32 {
    let mut h: u32 = 0x811c9dc5;
    for &byte in hdr_prefix
        .iter()
        .chain(session.iter())
        .chain(payload.iter())
    {
        h ^= byte as u32;
        h = h.wrapping_mul(0x01000193);
    }
    h
}

fn bloom_insert(bloom: &mut [u64; 4], turn_id: &str) {
    let h1 = fnv1a64(turn_id.as_bytes());
    let h2 = fnv1a64_seeded(0x9e3779b97f4a7c15 ^ h1, turn_id.as_bytes());
    for bit in [
        (h1 & 255) as usize,
        ((h1 >> 16) & 255) as usize,
        (h2 & 255) as usize,
    ] {
        bloom[bit >> 6] |= 1u64 << (bit & 63);
    }
}

fn bloom_may_contain(bloom: &[u64; 4], turn_id: &str) -> bool {
    let h1 = fnv1a64(turn_id.as_bytes());
    let h2 = fnv1a64_seeded(0x9e3779b97f4a7c15 ^ h1, turn_id.as_bytes());
    [
        (h1 & 255) as usize,
        ((h1 >> 16) & 255) as usize,
        (h2 & 255) as usize,
    ]
    .into_iter()
    .all(|bit| (bloom[bit >> 6] & (1u64 << (bit & 63))) != 0)
}

impl IdxHeader {
    fn encode(&self) -> [u8; 64] {
        let mut buf = [0u8; 64];
        buf[0..8].copy_from_slice(&IDX_MAGIC);
        buf[8..16].copy_from_slice(&self.indexed_len.to_le_bytes());
        buf[16..24].copy_from_slice(&self.tail_hash.to_le_bytes());
        buf[24..28].copy_from_slice(&self.bucket_count.to_le_bytes());
        buf[28..32].copy_from_slice(&self.record_count.to_le_bytes());
        buf[32..40].copy_from_slice(&self.data_len.to_le_bytes());
        let csum = fnv1a64(&buf[0..40]);
        buf[40..48].copy_from_slice(&csum.to_le_bytes());
        buf
    }

    fn decode(buf: &[u8; 64], idx_file_len: u64) -> Option<Self> {
        if buf[0..8] != IDX_MAGIC {
            return None;
        }
        let expected = fnv1a64(&buf[0..40]);
        let stored = u64::from_le_bytes(buf[40..48].try_into().ok()?);
        if expected != stored {
            return None;
        }
        let indexed_len = u64::from_le_bytes(buf[8..16].try_into().ok()?);
        let tail_hash = u64::from_le_bytes(buf[16..24].try_into().ok()?);
        let bucket_count = u32::from_le_bytes(buf[24..28].try_into().ok()?);
        let record_count = u32::from_le_bytes(buf[28..32].try_into().ok()?);
        let data_len = u64::from_le_bytes(buf[32..40].try_into().ok()?);
        let bc = bucket_count as usize;
        if !bc.is_power_of_two() || !(IDX_MIN_BUCKETS..=IDX_MAX_BUCKETS).contains(&bc) {
            return None;
        }
        let required_len = idx_data_start(bucket_count).checked_add(data_len)?;
        if required_len > idx_file_len {
            return None;
        }
        Some(Self {
            indexed_len,
            tail_hash,
            bucket_count,
            record_count,
            data_len,
        })
    }
}

fn compute_tail_hash(
    file: &mut File,
    up_to_len: u64,
    metrics: &mut IndexMetrics,
) -> io::Result<u64> {
    if up_to_len == 0 {
        return Ok(0);
    }
    let window = up_to_len.min(64) as usize;
    file.seek(SeekFrom::Start(up_to_len - window as u64))?;
    let mut buf = [0u8; 64];
    file.read_exact(&mut buf[..window])?;
    metrics.bytes_read += window as u64;
    Ok(fnv1a64(&buf[..window]))
}

// Compact bounds-checked ULEB128 binary codec for TurnNode / SessionLedger / RebuiltReceiptItem
fn put_varint(buf: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        buf.push((v as u8) | 0x80);
        v >>= 7;
    }
    buf.push(v as u8);
}

fn get_varint(data: &[u8], pos: &mut usize) -> Option<u64> {
    let mut val = 0u64;
    let mut shift = 0u32;
    loop {
        let b = *data.get(*pos)?;
        *pos += 1;
        val |= ((b & 0x7f) as u64).checked_shl(shift)?;
        if (b & 0x80) == 0 {
            return Some(val);
        }
        shift += 7;
        if shift >= 64 {
            return None;
        }
    }
}

fn put_str(buf: &mut Vec<u8>, s: &str) {
    put_varint(buf, s.len() as u64);
    buf.extend_from_slice(s.as_bytes());
}

fn get_str(data: &[u8], pos: &mut usize) -> Option<String> {
    let len = usize::try_from(get_varint(data, pos)?).ok()?;
    if len > 4096 || pos.checked_add(len)? > data.len() {
        return None;
    }
    let s = std::str::from_utf8(&data[*pos..*pos + len])
        .ok()?
        .to_owned();
    *pos += len;
    Some(s)
}

fn put_tokens(buf: &mut Vec<u8>, t: TokenCounts) {
    put_varint(buf, t.input);
    put_varint(buf, t.output);
    put_varint(buf, t.cache_read);
    put_varint(buf, t.cache_write);
    put_varint(buf, t.cache_write_1h);
    put_varint(buf, t.reasoning);
}

fn get_tokens(data: &[u8], pos: &mut usize) -> Option<TokenCounts> {
    Some(TokenCounts {
        input: get_varint(data, pos)?,
        output: get_varint(data, pos)?,
        cache_read: get_varint(data, pos)?,
        cache_write: get_varint(data, pos)?,
        cache_write_1h: get_varint(data, pos)?,
        reasoning: get_varint(data, pos)?,
    })
}

fn put_model_map(buf: &mut Vec<u8>, map: &BTreeMap<String, TokenCounts>) {
    put_varint(buf, map.len() as u64);
    for (k, v) in map {
        put_str(buf, k);
        put_tokens(buf, *v);
    }
}

fn get_model_map(data: &[u8], pos: &mut usize) -> Option<BTreeMap<String, TokenCounts>> {
    let cnt = usize::try_from(get_varint(data, pos)?).ok()?;
    if cnt > 256 {
        return None;
    }
    let mut map = BTreeMap::new();
    for _ in 0..cnt {
        let k = get_str(data, pos)?;
        let v = get_tokens(data, pos)?;
        map.insert(k, v);
    }
    Some(map)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct TurnRecord {
    turn_id: String,
    has_explicit_id: bool,
    main_tokens: TokenCounts,
    cum_models: BTreeMap<String, TokenCounts>,
    emitted: BTreeMap<String, TokenCounts>,
    failed: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct TurnNode {
    epoch_seq: u32,
    prior_epochs_bloom: [u64; 4],
    turn: TurnRecord,
}

impl TurnNode {
    fn encode(&self) -> Vec<u8> {
        let has_bloom = self.epoch_seq > 0;
        let mut buf = Vec::with_capacity(if has_bloom { 112 } else { 64 });
        put_varint(&mut buf, self.epoch_seq as u64);
        let flags = (u8::from(self.turn.failed))
            | (u8::from(self.turn.has_explicit_id) << 1)
            | (u8::from(has_bloom) << 2);
        buf.push(flags);
        if has_bloom {
            for &w in &self.prior_epochs_bloom {
                buf.extend_from_slice(&w.to_le_bytes());
            }
        }
        put_str(&mut buf, &self.turn.turn_id);
        put_tokens(&mut buf, self.turn.main_tokens);
        put_model_map(&mut buf, &self.turn.cum_models);
        put_model_map(&mut buf, &self.turn.emitted);
        buf
    }

    fn decode(data: &[u8]) -> Option<Self> {
        let mut pos = 0usize;
        let epoch_seq = u32::try_from(get_varint(data, &mut pos)?).ok()?;
        let flags = *data.get(pos)?;
        pos += 1;
        let mut prior_epochs_bloom = [0u64; 4];
        if (flags & 4) != 0 {
            if pos.checked_add(32)? > data.len() {
                return None;
            }
            for slot in &mut prior_epochs_bloom {
                *slot = u64::from_le_bytes(data[pos..pos + 8].try_into().ok()?);
                pos += 8;
            }
        }
        let turn_id = get_str(data, &mut pos)?;
        let main_tokens = get_tokens(data, &mut pos)?;
        let cum_models = get_model_map(data, &mut pos)?;
        let emitted = get_model_map(data, &mut pos)?;
        if pos != data.len() {
            return None;
        }
        Some(Self {
            epoch_seq,
            prior_epochs_bloom,
            turn: TurnRecord {
                turn_id,
                has_explicit_id: (flags & 2) != 0,
                main_tokens,
                cum_models,
                emitted,
                failed: (flags & 1) != 0,
            },
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct EpochLedger {
    turns: Vec<TurnRecord>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct SessionLedger {
    epochs: Vec<EpochLedger>,
}

impl SessionLedger {
    fn encode_binary(&self) -> Vec<u8> {
        let mut buf = Vec::new();
        put_varint(&mut buf, self.epochs.len() as u64);
        for ep in &self.epochs {
            put_varint(&mut buf, ep.turns.len() as u64);
            for t in &ep.turns {
                let flags = u8::from(t.failed) | (u8::from(t.has_explicit_id) << 1);
                buf.push(flags);
                put_str(&mut buf, &t.turn_id);
                put_tokens(&mut buf, t.main_tokens);
                put_model_map(&mut buf, &t.cum_models);
                put_model_map(&mut buf, &t.emitted);
            }
        }
        buf
    }

    fn decode_binary(data: &[u8]) -> Option<Self> {
        let mut pos = 0usize;
        let ep_cnt = usize::try_from(get_varint(data, &mut pos)?).ok()?;
        if ep_cnt > 65_536 {
            return None;
        }
        let mut epochs = Vec::with_capacity(ep_cnt.min(64));
        for _ in 0..ep_cnt {
            let t_cnt = usize::try_from(get_varint(data, &mut pos)?).ok()?;
            if t_cnt > 1_000_000 {
                return None;
            }
            let mut turns = Vec::with_capacity(t_cnt.min(256));
            for _ in 0..t_cnt {
                let flags = *data.get(pos)?;
                pos += 1;
                let turn_id = get_str(data, &mut pos)?;
                let main_tokens = get_tokens(data, &mut pos)?;
                let cum_models = get_model_map(data, &mut pos)?;
                let emitted = get_model_map(data, &mut pos)?;
                turns.push(TurnRecord {
                    turn_id,
                    has_explicit_id: (flags & 2) != 0,
                    main_tokens,
                    cum_models,
                    emitted,
                    failed: (flags & 1) != 0,
                });
            }
            epochs.push(EpochLedger { turns });
        }
        if pos != data.len() {
            return None;
        }
        Some(Self { epochs })
    }

    fn prior_epochs_bloom(&self) -> [u64; 4] {
        let mut b = [0u64; 4];
        if self.epochs.len() <= 1 {
            return b;
        }
        for ep in &self.epochs[..self.epochs.len() - 1] {
            for t in &ep.turns {
                bloom_insert(&mut b, &t.turn_id);
            }
        }
        b
    }
}

#[derive(Clone, Debug)]
struct RebuiltReceiptItem {
    request: String,
    model: String,
    tokens: TokenCounts,
    failed: bool,
    retracted: bool,
    auto_seq: bool,
}

impl RebuiltReceiptItem {
    fn encode_binary(&self) -> Vec<u8> {
        let mut buf = Vec::with_capacity(48);
        let flags = u8::from(self.failed)
            | (u8::from(self.retracted) << 1)
            | (u8::from(self.auto_seq) << 2);
        buf.push(flags);
        put_str(&mut buf, &self.request);
        put_str(&mut buf, &self.model);
        put_tokens(&mut buf, self.tokens);
        buf
    }

    fn decode_binary(data: &[u8]) -> Option<Self> {
        let mut pos = 0usize;
        let flags = *data.get(pos)?;
        pos += 1;
        let request = get_str(data, &mut pos)?;
        let model = get_str(data, &mut pos)?;
        let tokens = get_tokens(data, &mut pos)?;
        if pos != data.len() {
            return None;
        }
        Some(Self {
            request,
            model,
            tokens,
            failed: (flags & 1) != 0,
            retracted: (flags & 2) != 0,
            auto_seq: (flags & 4) != 0,
        })
    }
}

pub struct ClaudeTurnInput<'a> {
    pub session: &'a str,
    pub turn_id: &'a str,
    pub has_explicit_id: bool,
    pub reset_epoch: bool,
    pub at_ms: i64,
    pub caller: Option<&'a str>,
    pub fallback_model: Option<&'a str>,
    pub failed: bool,
    pub main_tokens: TokenCounts,
    pub cum_models: BTreeMap<String, TokenCounts>,
}

fn ge_billing(a: TokenCounts, b: TokenCounts) -> bool {
    a.input >= b.input
        && a.output >= b.output
        && a.cache_read >= b.cache_read
        && a.cache_write >= b.cache_write
        && a.cache_write_1h >= b.cache_write_1h
}

fn add_counts(mut a: TokenCounts, b: TokenCounts) -> TokenCounts {
    a.add(&b);
    a
}

fn sub_counts(a: TokenCounts, b: TokenCounts) -> TokenCounts {
    let output = a.output.saturating_sub(b.output);
    TokenCounts {
        input: a.input.saturating_sub(b.input),
        output,
        cache_read: a.cache_read.saturating_sub(b.cache_read),
        cache_write: a.cache_write.saturating_sub(b.cache_write),
        cache_write_1h: a.cache_write_1h.saturating_sub(b.cache_write_1h),
        reasoning: a.reasoning.saturating_sub(b.reasoning).min(output),
    }
}

fn sum_map(map: &BTreeMap<String, TokenCounts>) -> TokenCounts {
    let mut total = TokenCounts::default();
    for counts in map.values() {
        total.add(counts);
    }
    total
}

fn dominates_turn(
    cur_map: &BTreeMap<String, TokenCounts>,
    cur_main: TokenCounts,
    prev_map: &BTreeMap<String, TokenCounts>,
) -> bool {
    if !prev_map
        .iter()
        .all(|(m, pt)| cur_map.get(m).is_some_and(|ct| ge_billing(*ct, *pt)))
    {
        return false;
    }
    let sum_cur = sum_map(cur_map);
    let sum_prev = sum_map(prev_map);
    if cur_main.total() > 0 {
        ge_billing(sum_cur, add_counts(sum_prev, cur_main))
    } else {
        ge_billing(sum_cur, sum_prev) && sum_cur.total() > sum_prev.total()
    }
}

fn claude_request_id(turn_id: &str, multi: bool, model: &str) -> String {
    if !multi {
        turn_id.to_owned()
    } else {
        compose_turn_and_model(turn_id, model).unwrap_or_else(|| turn_id.to_owned())
    }
}

fn compute_turn_deltas(
    turn: &TurnRecord,
    prev_map: Option<&BTreeMap<String, TokenCounts>>,
) -> BTreeMap<String, TokenCounts> {
    let multi = turn.cum_models.len() > 1;
    let mut out = BTreeMap::new();
    for (m, cur) in &turn.cum_models {
        let mut delta = match prev_map.and_then(|pm| pm.get(m)) {
            Some(prev) => sub_counts(*cur, *prev),
            None => *cur,
        };
        if !multi && delta.reasoning == 0 && turn.main_tokens.reasoning > 0 {
            delta.reasoning = turn.main_tokens.reasoning.min(delta.output);
        }
        if delta.total() > 0 {
            out.insert(m.clone(), delta);
        }
    }
    out
}

enum LedgerDelta {
    Unchanged,
    AppendedTip(TurnNode),
    MutatedInterior,
}

impl SessionLedger {
    fn from_parts(
        base: Option<SessionLedger>,
        mut turn_nodes_rev: Vec<(u32, TurnRecord)>,
        rebuilt_items: &[RebuiltReceiptItem],
    ) -> Self {
        let mut ledger = base.unwrap_or_default();
        if !turn_nodes_rev.is_empty() {
            turn_nodes_rev.reverse();
            let mut cur_ep_seq: Option<u32> = None;
            for (ep_seq, turn) in turn_nodes_rev {
                if ledger.epochs.is_empty() || cur_ep_seq.is_some_and(|prev| ep_seq != prev) {
                    ledger.epochs.push(EpochLedger::default());
                }
                cur_ep_seq = Some(ep_seq);
                if let Some(ep) = ledger.epochs.last_mut() {
                    ep.turns.push(turn);
                }
            }
        }
        if rebuilt_items.is_empty() {
            return ledger;
        }
        let mut order: Vec<String> = Vec::new();
        let mut by_req: HashMap<String, &RebuiltReceiptItem> = HashMap::new();
        for item in rebuilt_items {
            if !by_req.contains_key(&item.request) {
                order.push(item.request.clone());
            }
            by_req.insert(item.request.clone(), item);
        }
        let mut turn_order: Vec<(String, bool)> = Vec::new();
        let mut turn_models: HashMap<(String, bool), (BTreeMap<String, TokenCounts>, bool)> =
            HashMap::new();
        for req in order {
            let Some(item) = by_req.get(&req) else {
                continue;
            };
            let turn_id = req
                .split_once("._")
                .map(|(t, _)| t.to_owned())
                .unwrap_or_else(|| req.clone());
            let has_explicit_id = !item.auto_seq;
            if ledger.epochs.iter().any(|ep| {
                ep.turns
                    .iter()
                    .any(|t| t.has_explicit_id == has_explicit_id && t.turn_id == turn_id)
            }) {
                continue;
            }
            let key = (turn_id, has_explicit_id);
            let entry = turn_models.entry(key.clone()).or_insert_with(|| {
                turn_order.push(key);
                (BTreeMap::new(), false)
            });
            if item.retracted {
                entry.0.remove(&item.model);
            } else if item.tokens.total() > 0 {
                entry.0.insert(item.model.clone(), item.tokens);
                entry.1 |= item.failed;
            }
        }
        if turn_order.is_empty() {
            return ledger;
        }
        if ledger.epochs.is_empty() {
            ledger.epochs.push(EpochLedger::default());
        }
        let Some(epoch) = ledger.epochs.last_mut() else {
            return ledger;
        };
        let mut running_cum = epoch
            .turns
            .last()
            .map(|t| t.cum_models.clone())
            .unwrap_or_default();
        for (tid, has_explicit_id) in turn_order {
            let Some((deltas, failed)) = turn_models.remove(&(tid.clone(), has_explicit_id)) else {
                continue;
            };
            if deltas.is_empty() {
                continue;
            }
            for (m, d) in &deltas {
                running_cum.entry(m.clone()).or_default().add(d);
            }
            let main_sum = sum_map(&deltas);
            epoch.turns.push(TurnRecord {
                turn_id: tid,
                has_explicit_id,
                main_tokens: main_sum,
                cum_models: running_cum.clone(),
                emitted: deltas,
                failed,
            });
        }
        ledger
    }

    fn apply_turn(&mut self, input: &ClaudeTurnInput<'_>) -> (Vec<WireReceipt>, LedgerDelta) {
        let mut out = Vec::new();
        let caller = input.caller.map(str::to_owned);

        for ep in &mut self.epochs {
            if let Some(pos) = ep.turns.iter().position(|t| {
                (t.has_explicit_id == input.has_explicit_id && t.turn_id == input.turn_id)
                    || (input.has_explicit_id
                        && t.has_explicit_id
                        && decode_id(&t.turn_id) == decode_id(input.turn_id))
            }) {
                if ep.turns[pos].cum_models == input.cum_models
                    && ep.turns[pos].failed == input.failed
                {
                    let multi = ep.turns[pos].cum_models.len() > 1;
                    for (m, delta) in &ep.turns[pos].emitted {
                        out.push(WireReceipt {
                            session: input.session.to_owned(),
                            request: claude_request_id(&ep.turns[pos].turn_id, multi, m),
                            model: resolve_model_name(m, input.fallback_model),
                            at_ms: input.at_ms,
                            tokens: *delta,
                            caller: caller.clone(),
                            failed: ep.turns[pos].failed,
                            retracted: false,
                            auto_seq: !ep.turns[pos].has_explicit_id,
                        });
                    }
                    return (out, LedgerDelta::Unchanged);
                }
                let prev_ok = pos == 0
                    || dominates_turn(
                        &input.cum_models,
                        input.main_tokens,
                        &ep.turns[pos - 1].cum_models,
                    );
                let next_ok = pos + 1 >= ep.turns.len()
                    || dominates_turn(
                        &ep.turns[pos + 1].cum_models,
                        ep.turns[pos + 1].main_tokens,
                        &input.cum_models,
                    );
                if prev_ok && next_ok {
                    ep.turns[pos].cum_models = input.cum_models.clone();
                    ep.turns[pos].main_tokens = input.main_tokens;
                    ep.turns[pos].failed = input.failed;
                    recompute_and_emit(ep, pos, input, &mut out);
                    if pos + 1 < ep.turns.len() {
                        recompute_and_emit_successor(ep, pos + 1, input, &mut out);
                    }
                    return (out, LedgerDelta::MutatedInterior);
                }
            }
        }

        if input.reset_epoch || self.epochs.is_empty() {
            let mut turn = TurnRecord {
                turn_id: input.turn_id.to_owned(),
                has_explicit_id: input.has_explicit_id,
                main_tokens: input.main_tokens,
                cum_models: input.cum_models.clone(),
                emitted: BTreeMap::new(),
                failed: input.failed,
            };
            let deltas = compute_turn_deltas(&turn, None);
            let multi = turn.cum_models.len() > 1;
            for (m, delta) in &deltas {
                out.push(WireReceipt {
                    session: input.session.to_owned(),
                    request: claude_request_id(&turn.turn_id, multi, m),
                    model: resolve_model_name(m, input.fallback_model),
                    at_ms: input.at_ms,
                    tokens: *delta,
                    caller: caller.clone(),
                    failed: turn.failed,
                    retracted: false,
                    auto_seq: !turn.has_explicit_id,
                });
            }
            turn.emitted = deltas;
            self.epochs.push(EpochLedger {
                turns: vec![turn.clone()],
            });
            let node = TurnNode {
                epoch_seq: (self.epochs.len() - 1) as u32,
                prior_epochs_bloom: self.prior_epochs_bloom(),
                turn,
            };
            return (out, LedgerDelta::AppendedTip(node));
        }

        let target_total = sum_map(&input.cum_models).total();
        let last_ep_idx = self.epochs.len() - 1;
        for ep_idx in (0..self.epochs.len()).rev() {
            let prev_len = self.epochs[ep_idx].turns.len();
            let pos = self.epochs[ep_idx]
                .turns
                .partition_point(|t| sum_map(&t.cum_models).total() <= target_total);
            let prev_ok = pos == 0
                || dominates_turn(
                    &input.cum_models,
                    input.main_tokens,
                    &self.epochs[ep_idx].turns[pos - 1].cum_models,
                );
            let next_ok = pos >= prev_len
                || dominates_turn(
                    &self.epochs[ep_idx].turns[pos].cum_models,
                    self.epochs[ep_idx].turns[pos].main_tokens,
                    &input.cum_models,
                );
            if prev_ok && next_ok {
                self.epochs[ep_idx].turns.insert(
                    pos,
                    TurnRecord {
                        turn_id: input.turn_id.to_owned(),
                        has_explicit_id: input.has_explicit_id,
                        main_tokens: input.main_tokens,
                        cum_models: input.cum_models.clone(),
                        emitted: BTreeMap::new(),
                        failed: input.failed,
                    },
                );
                recompute_and_emit(&mut self.epochs[ep_idx], pos, input, &mut out);
                if pos + 1 < self.epochs[ep_idx].turns.len() {
                    recompute_and_emit_successor(
                        &mut self.epochs[ep_idx],
                        pos + 1,
                        input,
                        &mut out,
                    );
                }
                if ep_idx == last_ep_idx && pos == prev_len {
                    let appended = self.epochs[ep_idx].turns[pos].clone();
                    let node = TurnNode {
                        epoch_seq: last_ep_idx as u32,
                        prior_epochs_bloom: self.prior_epochs_bloom(),
                        turn: appended,
                    };
                    return (out, LedgerDelta::AppendedTip(node));
                }
                return (out, LedgerDelta::MutatedInterior);
            }
        }

        let mut turn = TurnRecord {
            turn_id: input.turn_id.to_owned(),
            has_explicit_id: input.has_explicit_id,
            main_tokens: input.main_tokens,
            cum_models: input.cum_models.clone(),
            emitted: BTreeMap::new(),
            failed: input.failed,
        };
        let deltas = compute_turn_deltas(&turn, None);
        let multi = turn.cum_models.len() > 1;
        for (m, delta) in &deltas {
            out.push(WireReceipt {
                session: input.session.to_owned(),
                request: claude_request_id(&turn.turn_id, multi, m),
                model: resolve_model_name(m, input.fallback_model),
                at_ms: input.at_ms,
                tokens: *delta,
                caller: caller.clone(),
                failed: turn.failed,
                retracted: false,
                auto_seq: !turn.has_explicit_id,
            });
        }
        turn.emitted = deltas;
        self.epochs.push(EpochLedger {
            turns: vec![turn.clone()],
        });
        let node = TurnNode {
            epoch_seq: (self.epochs.len() - 1) as u32,
            prior_epochs_bloom: self.prior_epochs_bloom(),
            turn,
        };
        (out, LedgerDelta::AppendedTip(node))
    }
}

fn resolve_model_name(m: &str, fallback: Option<&str>) -> String {
    if m != "unknown" {
        m.to_owned()
    } else {
        fallback.unwrap_or("unknown").to_owned()
    }
}

fn recompute_and_emit(
    ep: &mut EpochLedger,
    pos: usize,
    input: &ClaudeTurnInput<'_>,
    out: &mut Vec<WireReceipt>,
) {
    let prev_map = (pos > 0).then(|| ep.turns[pos - 1].cum_models.clone());
    let new_deltas = compute_turn_deltas(&ep.turns[pos], prev_map.as_ref());
    let old_emitted = std::mem::replace(&mut ep.turns[pos].emitted, new_deltas.clone());
    let multi = ep.turns[pos].cum_models.len() > 1;
    let tid = ep.turns[pos].turn_id.clone();
    let failed = ep.turns[pos].failed;
    let auto_seq = !ep.turns[pos].has_explicit_id;
    for (m, delta) in &new_deltas {
        out.push(WireReceipt {
            session: input.session.to_owned(),
            request: claude_request_id(&tid, multi, m),
            model: resolve_model_name(m, input.fallback_model),
            at_ms: input.at_ms,
            tokens: *delta,
            caller: input.caller.map(str::to_owned),
            failed,
            retracted: false,
            auto_seq,
        });
    }
    for m in old_emitted.keys() {
        if !new_deltas.contains_key(m) {
            out.push(WireReceipt {
                session: input.session.to_owned(),
                request: claude_request_id(&tid, multi, m),
                model: resolve_model_name(m, input.fallback_model),
                at_ms: input.at_ms,
                tokens: TokenCounts::default(),
                caller: input.caller.map(str::to_owned),
                failed,
                retracted: true,
                auto_seq,
            });
        }
    }
}

fn recompute_and_emit_successor(
    ep: &mut EpochLedger,
    pos: usize,
    input: &ClaudeTurnInput<'_>,
    out: &mut Vec<WireReceipt>,
) {
    let prev_map = (pos > 0).then(|| ep.turns[pos - 1].cum_models.clone());
    let new_deltas = compute_turn_deltas(&ep.turns[pos], prev_map.as_ref());
    if new_deltas == ep.turns[pos].emitted {
        return;
    }
    let old_emitted = std::mem::replace(&mut ep.turns[pos].emitted, new_deltas.clone());
    let multi = ep.turns[pos].cum_models.len() > 1;
    let tid = ep.turns[pos].turn_id.clone();
    let failed = ep.turns[pos].failed;
    let auto_seq = !ep.turns[pos].has_explicit_id;
    for (m, delta) in &new_deltas {
        if old_emitted.get(m) != Some(delta) {
            out.push(WireReceipt {
                session: input.session.to_owned(),
                request: claude_request_id(&tid, multi, m),
                model: resolve_model_name(m, input.fallback_model),
                at_ms: input.at_ms,
                tokens: *delta,
                caller: input.caller.map(str::to_owned),
                failed,
                retracted: false,
                auto_seq,
            });
        }
    }
    for m in old_emitted.keys() {
        if !new_deltas.contains_key(m) {
            out.push(WireReceipt {
                session: input.session.to_owned(),
                request: claude_request_id(&tid, multi, m),
                model: resolve_model_name(m, input.fallback_model),
                at_ms: input.at_ms,
                tokens: TokenCounts::default(),
                caller: input.caller.map(str::to_owned),
                failed,
                retracted: true,
                auto_seq,
            });
        }
    }
}

fn encode_record(
    other_sess_off: u64,
    prev_sess_off: u64,
    sess_hash: u64,
    session: &[u8],
    kind: u8,
    payload: &[u8],
) -> Vec<u8> {
    let mut rec = Vec::with_capacity(REC_HDR_LEN + session.len() + payload.len());
    rec.extend_from_slice(&other_sess_off.to_le_bytes());
    rec.extend_from_slice(&prev_sess_off.to_le_bytes());
    rec.extend_from_slice(&sess_hash.to_le_bytes());
    rec.extend_from_slice(&(session.len() as u16).to_le_bytes());
    rec.push(kind);
    rec.push(0);
    rec.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    let crc = fnv1a32_triple(&rec[0..32], session, payload);
    rec.extend_from_slice(&crc.to_le_bytes());
    rec.extend_from_slice(session);
    rec.extend_from_slice(payload);
    rec
}

struct VerifiedRecord {
    prev_sess_off: u64,
    kind: u8,
    payload: Vec<u8>,
}

struct ParsedRecHdr {
    raw: [u8; REC_HDR_LEN],
    other_sess_off: u64,
    prev_sess_off: u64,
    sess_hash: u64,
    sess_len: usize,
    kind: u8,
    payload_len: usize,
    stored_crc: u32,
}

fn read_record_header(
    idx_file: &mut File,
    off: u64,
    data_start: u64,
    valid_end: u64,
    metrics: &mut IndexMetrics,
) -> Result<ParsedRecHdr, ()> {
    if off < data_start
        || off
            .checked_add(REC_HDR_LEN as u64)
            .is_none_or(|e| e > valid_end)
    {
        return Err(());
    }
    idx_file.seek(SeekFrom::Start(off)).map_err(|_| ())?;
    let mut rh = [0u8; REC_HDR_LEN];
    idx_file.read_exact(&mut rh).map_err(|_| ())?;
    metrics.bytes_read += REC_HDR_LEN as u64;

    let other_sess_off = u64::from_le_bytes(rh[0..8].try_into().map_err(|_| ())?);
    let prev_sess_off = u64::from_le_bytes(rh[8..16].try_into().map_err(|_| ())?);
    let sess_hash = u64::from_le_bytes(rh[16..24].try_into().map_err(|_| ())?);
    let sess_len = u16::from_le_bytes(rh[24..26].try_into().map_err(|_| ())?) as usize;
    let kind = rh[26];
    let payload_len = u32::from_le_bytes(rh[28..32].try_into().map_err(|_| ())?) as usize;
    let stored_crc = u32::from_le_bytes(rh[32..36].try_into().map_err(|_| ())?);

    let rec_end = off
        .checked_add(REC_HDR_LEN as u64)
        .and_then(|x| x.checked_add(sess_len as u64))
        .and_then(|x| x.checked_add(payload_len as u64))
        .ok_or(())?;
    if rec_end > valid_end
        || (other_sess_off != 0 && (other_sess_off < data_start || other_sess_off >= off))
        || (prev_sess_off != 0 && (prev_sess_off < data_start || prev_sess_off >= off))
    {
        return Err(());
    }
    Ok(ParsedRecHdr {
        raw: rh,
        other_sess_off,
        prev_sess_off,
        sess_hash,
        sess_len,
        kind,
        payload_len,
        stored_crc,
    })
}

struct SessionHeadLookup {
    slot_pos: u64,
    sess_hash: u64,
    found_off: u64,
    new_other_sess_off: u64,
    other_hops: u64,
    head_rec: Option<VerifiedRecord>,
}

fn find_session_head(
    idx_file: &mut File,
    hdr: &IdxHeader,
    session: &str,
    metrics: &mut IndexMetrics,
) -> Result<SessionHeadLookup, ()> {
    let sess_bytes = session.as_bytes();
    let target_hash = fnv1a64(sess_bytes);
    let slot = (target_hash as usize) & (hdr.bucket_count as usize - 1);
    let slot_pos = IDX_HEADER_LEN + (slot as u64) * 8;
    idx_file.seek(SeekFrom::Start(slot_pos)).map_err(|_| ())?;
    let mut off_buf = [0u8; 8];
    idx_file.read_exact(&mut off_buf).map_err(|_| ())?;
    metrics.bytes_read += 8;
    let slot_head_off = u64::from_le_bytes(off_buf);
    if slot_head_off == 0 {
        return Ok(SessionHeadLookup {
            slot_pos,
            sess_hash: target_hash,
            found_off: 0,
            new_other_sess_off: 0,
            other_hops: 0,
            head_rec: None,
        });
    }

    let data_start = idx_data_start(hdr.bucket_count);
    let valid_end = data_start + hdr.data_len;
    let mut off = slot_head_off;
    let mut other_hops = 0u64;

    while off != 0 {
        metrics.bucket_hops += 1;
        if metrics.bucket_hops > (hdr.record_count as u64).saturating_add(1) {
            return Err(());
        }
        let ParsedRecHdr {
            raw: rh,
            other_sess_off,
            prev_sess_off,
            sess_hash,
            sess_len,
            kind,
            payload_len,
            stored_crc,
        } = read_record_header(idx_file, off, data_start, valid_end, metrics)?;

        if sess_hash != target_hash || sess_len != sess_bytes.len() {
            other_hops += 1;
            off = other_sess_off;
            continue;
        }
        let mut s_buf = vec![0u8; sess_len];
        idx_file.read_exact(&mut s_buf).map_err(|_| ())?;
        let mut p_buf = vec![0u8; payload_len];
        idx_file.read_exact(&mut p_buf).map_err(|_| ())?;
        metrics.bytes_read += (sess_len + payload_len) as u64;
        if fnv1a32_triple(&rh[0..32], &s_buf, &p_buf) != stored_crc {
            return Err(());
        }
        if s_buf != sess_bytes {
            other_hops += 1;
            off = other_sess_off;
            continue;
        }
        let new_other = if off == slot_head_off {
            other_sess_off
        } else {
            slot_head_off
        };
        return Ok(SessionHeadLookup {
            slot_pos,
            sess_hash: target_hash,
            found_off: off,
            new_other_sess_off: new_other,
            other_hops,
            head_rec: Some(VerifiedRecord {
                prev_sess_off,
                kind,
                payload: p_buf,
            }),
        });
    }

    Ok(SessionHeadLookup {
        slot_pos,
        sess_hash: target_hash,
        found_off: 0,
        new_other_sess_off: slot_head_off,
        other_hops,
        head_rec: None,
    })
}

fn load_full_session_ledger(
    idx_file: &mut File,
    hdr: &IdxHeader,
    session: &str,
    lookup: &SessionHeadLookup,
    metrics: &mut IndexMetrics,
) -> Result<SessionLedger, ()> {
    let Some(ref first) = lookup.head_rec else {
        return Ok(SessionLedger::default());
    };
    let sess_bytes = session.as_bytes();
    let data_start = idx_data_start(hdr.bucket_count);
    let valid_end = data_start + hdr.data_len;

    let mut base_ledger: Option<SessionLedger> = None;
    let mut turn_nodes_rev: Vec<(u32, TurnRecord)> = Vec::new();
    let mut rebuilt_rev: Vec<RebuiltReceiptItem> = Vec::new();

    // Process already-verified head record without re-reading disk
    let mut next_prev_off = match first.kind {
        KIND_TURN_NODE => {
            let node = TurnNode::decode(&first.payload).ok_or(())?;
            turn_nodes_rev.push((node.epoch_seq, node.turn));
            first.prev_sess_off
        }
        KIND_LEDGER_SNAPSHOT => {
            base_ledger = Some(SessionLedger::decode_binary(&first.payload).ok_or(())?);
            0
        }
        KIND_REBUILT_RECEIPT => {
            let item = RebuiltReceiptItem::decode_binary(&first.payload).ok_or(())?;
            rebuilt_rev.push(item);
            first.prev_sess_off
        }
        _ => return Err(()),
    };

    let mut chain_steps = 0u64;
    while next_prev_off != 0 {
        chain_steps += 1;
        metrics.bucket_hops += 1;
        if chain_steps > (hdr.record_count as u64).saturating_add(1) {
            return Err(());
        }
        let ParsedRecHdr {
            raw: rh,
            other_sess_off: _,
            prev_sess_off,
            sess_hash,
            sess_len,
            kind,
            payload_len,
            stored_crc,
        } = read_record_header(idx_file, next_prev_off, data_start, valid_end, metrics)?;
        if sess_hash != lookup.sess_hash || sess_len != sess_bytes.len() {
            return Err(());
        }
        let mut s_buf = vec![0u8; sess_len];
        idx_file.read_exact(&mut s_buf).map_err(|_| ())?;
        let mut p_buf = vec![0u8; payload_len];
        idx_file.read_exact(&mut p_buf).map_err(|_| ())?;
        metrics.bytes_read += (sess_len + payload_len) as u64;
        if fnv1a32_triple(&rh[0..32], &s_buf, &p_buf) != stored_crc || s_buf != sess_bytes {
            return Err(());
        }
        match kind {
            KIND_TURN_NODE => {
                let node = TurnNode::decode(&p_buf).ok_or(())?;
                turn_nodes_rev.push((node.epoch_seq, node.turn));
                next_prev_off = prev_sess_off;
            }
            KIND_LEDGER_SNAPSHOT => {
                base_ledger = Some(SessionLedger::decode_binary(&p_buf).ok_or(())?);
                break;
            }
            KIND_REBUILT_RECEIPT => {
                let item = RebuiltReceiptItem::decode_binary(&p_buf).ok_or(())?;
                rebuilt_rev.push(item);
                next_prev_off = prev_sess_off;
            }
            _ => return Err(()),
        }
    }

    rebuilt_rev.reverse();
    if !rebuilt_rev.is_empty() && !turn_nodes_rev.is_empty() {
        let with_rebuilt = SessionLedger::from_parts(base_ledger, Vec::new(), &rebuilt_rev);
        Ok(SessionLedger::from_parts(
            Some(with_rebuilt),
            turn_nodes_rev,
            &[],
        ))
    } else {
        Ok(SessionLedger::from_parts(
            base_ledger,
            turn_nodes_rev,
            &rebuilt_rev,
        ))
    }
}

fn create_empty_index(
    idx_path: &Path,
    metrics: &mut IndexMetrics,
) -> io::Result<(File, IdxHeader)> {
    let bc = IDX_MIN_BUCKETS as u32;
    let tmp = idx_path.with_extension("idx.tmp");
    {
        let f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp)?;
        f.set_len(idx_data_start(bc))?;
        let mut bw = BufWriter::new(f);
        let hdr = IdxHeader {
            indexed_len: 0,
            tail_hash: 0,
            bucket_count: bc,
            record_count: 0,
            data_len: 0,
        };
        bw.seek(SeekFrom::Start(0))?;
        bw.write_all(&hdr.encode())?;
        bw.flush()?;
        metrics.bytes_written += idx_data_start(bc);
    }
    fs::rename(&tmp, idx_path)?;
    let f = OpenOptions::new().read(true).write(true).open(idx_path)?;
    Ok((
        f,
        IdxHeader {
            indexed_len: 0,
            tail_hash: 0,
            bucket_count: bc,
            record_count: 0,
            data_len: 0,
        },
    ))
}

#[cold]
#[inline(never)]
fn rebuild_index(
    jsonl_file: &mut File,
    jsonl_len: u64,
    idx_path: &Path,
    metrics: &mut IndexMetrics,
) -> io::Result<(File, IdxHeader)> {
    metrics.rebuilt = true;
    let tail_hash = compute_tail_hash(jsonl_file, jsonl_len, metrics)?;
    jsonl_file.seek(SeekFrom::Start(0))?;

    let est_records = ((jsonl_len / 140) as usize).max(IDX_MIN_BUCKETS);
    let bucket_len = est_records
        .next_power_of_two()
        .clamp(IDX_MIN_BUCKETS, IDX_MAX_BUCKETS);
    let bc = bucket_len as u32;
    let data_start = idx_data_start(bc);
    let tmp = idx_path.with_extension("idx.tmp");
    let mut buckets = vec![0u64; bucket_len];
    let mut sess_latest_in_slot: HashMap<String, (u64, u64)> = HashMap::new();
    let mut data_len = 0u64;
    let mut record_count = 0u32;

    {
        let out_file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp)?;
        out_file.set_len(data_start)?;
        let mut writer = BufWriter::with_capacity(64 * 1024, out_file);
        writer.seek(SeekFrom::Start(data_start))?;

        let mut reader = BufReader::with_capacity(64 * 1024, jsonl_file.try_clone()?);
        let mut line = String::new();
        let mut remaining = jsonl_len;
        while remaining > 0 {
            line.clear();
            let n_read = reader.read_line(&mut line)?;
            if n_read == 0 {
                break;
            }
            metrics.bytes_read += n_read as u64;
            metrics.jsonl_lines_parsed += 1;
            remaining = remaining.saturating_sub(n_read as u64);
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Ok(r) = serde_json::from_str::<WireReceipt>(trimmed) else {
                continue;
            };
            if !r.valid() {
                continue;
            }
            let item = RebuiltReceiptItem {
                request: r.request,
                model: r.model,
                tokens: r.tokens,
                failed: r.failed,
                retracted: r.retracted,
                auto_seq: r.auto_seq,
            };
            let payload = item.encode_binary();
            let sess_bytes = r.session.as_bytes();
            let h = fnv1a64(sess_bytes);
            let slot = (h as usize) & (bucket_len - 1);
            let slot_head = buckets[slot];
            let (prev_sess_off, other_sess_off) = match sess_latest_in_slot.get(&r.session) {
                Some(&(prev_off, prev_other)) if prev_off == slot_head => (prev_off, prev_other),
                Some(&(prev_off, _)) => (prev_off, slot_head),
                None => (0, slot_head),
            };
            let rec_off = data_start + data_len;
            let rec = encode_record(
                other_sess_off,
                prev_sess_off,
                h,
                sess_bytes,
                KIND_REBUILT_RECEIPT,
                &payload,
            );
            writer.write_all(&rec)?;
            buckets[slot] = rec_off;
            sess_latest_in_slot.insert(r.session, (rec_off, other_sess_off));
            data_len += rec.len() as u64;
            record_count = record_count.saturating_add(1);
        }

        writer.seek(SeekFrom::Start(IDX_HEADER_LEN))?;
        let mut slot_bytes = Vec::with_capacity(64 * 1024);
        for &off in &buckets {
            slot_bytes.extend_from_slice(&off.to_le_bytes());
            if slot_bytes.len() >= 64 * 1024 {
                writer.write_all(&slot_bytes)?;
                slot_bytes.clear();
            }
        }
        if !slot_bytes.is_empty() {
            writer.write_all(&slot_bytes)?;
        }

        let hdr = IdxHeader {
            indexed_len: jsonl_len,
            tail_hash,
            bucket_count: bc,
            record_count,
            data_len,
        };
        writer.seek(SeekFrom::Start(0))?;
        writer.write_all(&hdr.encode())?;
        writer.flush()?;
        metrics.bytes_written += data_start + data_len;
    }

    fs::rename(&tmp, idx_path)?;
    let idx_file = OpenOptions::new().read(true).write(true).open(idx_path)?;
    Ok((
        idx_file,
        IdxHeader {
            indexed_len: jsonl_len,
            tail_hash,
            bucket_count: bc,
            record_count,
            data_len,
        },
    ))
}

#[cold]
#[inline(never)]
fn catch_up_unindexed_tail(
    jsonl_file: &mut File,
    jsonl_len: u64,
    idx_file: &mut File,
    hdr: &mut IdxHeader,
    metrics: &mut IndexMetrics,
) -> Result<(), ()> {
    if jsonl_len <= hdr.indexed_len {
        return Ok(());
    }
    jsonl_file
        .seek(SeekFrom::Start(hdr.indexed_len))
        .map_err(|_| ())?;
    let delta_bytes = jsonl_len - hdr.indexed_len;
    let mut reader = BufReader::new(jsonl_file.try_clone().map_err(|_| ())?.take(delta_bytes));
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader.read_line(&mut line).map_err(|_| ())?;
        if n == 0 {
            break;
        }
        metrics.bytes_read += n as u64;
        metrics.jsonl_lines_parsed += 1;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(r) = serde_json::from_str::<WireReceipt>(trimmed) else {
            continue;
        };
        if !r.valid() {
            continue;
        }
        let lookup = find_session_head(idx_file, hdr, &r.session, metrics)?;
        if lookup.other_hops > MAX_OTHER_SESSION_HOPS {
            return Err(());
        }
        let item = RebuiltReceiptItem {
            request: r.request,
            model: r.model,
            tokens: r.tokens,
            failed: r.failed,
            retracted: r.retracted,
            auto_seq: r.auto_seq,
        };
        let payload = item.encode_binary();
        append_session_record(
            idx_file,
            hdr,
            &lookup,
            r.session.as_bytes(),
            KIND_REBUILT_RECEIPT,
            lookup.found_off,
            &payload,
            metrics,
        )
        .map_err(|_| ())?;
    }
    hdr.indexed_len = jsonl_len;
    hdr.tail_hash = compute_tail_hash(jsonl_file, jsonl_len, metrics).map_err(|_| ())?;
    idx_file.seek(SeekFrom::Start(0)).map_err(|_| ())?;
    idx_file.write_all(&hdr.encode()).map_err(|_| ())?;
    metrics.bytes_written += IDX_HEADER_LEN;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn append_session_record(
    idx_file: &mut File,
    hdr: &mut IdxHeader,
    lookup: &SessionHeadLookup,
    sess_bytes: &[u8],
    kind: u8,
    prev_sess_off: u64,
    payload: &[u8],
    metrics: &mut IndexMetrics,
) -> io::Result<()> {
    let rec_off = idx_data_start(hdr.bucket_count) + hdr.data_len;
    let rec = encode_record(
        lookup.new_other_sess_off,
        prev_sess_off,
        lookup.sess_hash,
        sess_bytes,
        kind,
        payload,
    );
    idx_file.seek(SeekFrom::Start(rec_off))?;
    idx_file.write_all(&rec)?;

    idx_file.seek(SeekFrom::Start(lookup.slot_pos))?;
    idx_file.write_all(&rec_off.to_le_bytes())?;

    metrics.bytes_written += rec.len() as u64 + 8;
    hdr.data_len += rec.len() as u64;
    hdr.record_count = hdr.record_count.saturating_add(1);
    Ok(())
}

fn open_verified_index(
    jsonl_file: &mut File,
    jsonl_len: u64,
    idx_path: &Path,
    metrics: &mut IndexMetrics,
) -> Result<(File, IdxHeader), ()> {
    let mut idx_file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(idx_path)
        .map_err(|_| ())?;
    let idx_len = idx_file.metadata().map_err(|_| ())?.len();
    if idx_len < idx_data_start(IDX_MIN_BUCKETS as u32) {
        return Err(());
    }
    let mut hbuf = [0u8; 64];
    idx_file.read_exact(&mut hbuf).map_err(|_| ())?;
    metrics.bytes_read += 64;
    let hdr = IdxHeader::decode(&hbuf, idx_len).ok_or(())?;
    if jsonl_len < hdr.indexed_len {
        return Err(());
    }
    if hdr.indexed_len > 0 {
        let actual_tail =
            compute_tail_hash(jsonl_file, hdr.indexed_len, metrics).map_err(|_| ())?;
        if actual_tail != hdr.tail_hash {
            return Err(());
        }
    }
    Ok((idx_file, hdr))
}

enum EvaluatedTurn {
    Ready {
        receipts: Vec<WireReceipt>,
        record: Option<(u8, u64, Vec<u8>)>,
    },
    NeedFullLedger,
}

fn try_fast_turn(
    input: &ClaudeTurnInput<'_>,
    lookup: &SessionHeadLookup,
) -> Result<EvaluatedTurn, ()> {
    let caller = input.caller.map(str::to_owned);
    match lookup.head_rec {
        None => {
            // Brand-new session: 0 prior turns -> O(1) direct delta
            let mut turn = TurnRecord {
                turn_id: input.turn_id.to_owned(),
                has_explicit_id: input.has_explicit_id,
                main_tokens: input.main_tokens,
                cum_models: input.cum_models.clone(),
                emitted: BTreeMap::new(),
                failed: input.failed,
            };
            let deltas = compute_turn_deltas(&turn, None);
            let multi = turn.cum_models.len() > 1;
            let mut receipts = Vec::with_capacity(deltas.len());
            for (m, delta) in &deltas {
                receipts.push(WireReceipt {
                    session: input.session.to_owned(),
                    request: claude_request_id(&turn.turn_id, multi, m),
                    model: resolve_model_name(m, input.fallback_model),
                    at_ms: input.at_ms,
                    tokens: *delta,
                    caller: caller.clone(),
                    failed: turn.failed,
                    retracted: false,
                    auto_seq: !turn.has_explicit_id,
                });
            }
            turn.emitted = deltas;
            let node = TurnNode {
                epoch_seq: 0,
                prior_epochs_bloom: [0; 4],
                turn,
            };
            Ok(EvaluatedTurn::Ready {
                receipts,
                record: Some((KIND_TURN_NODE, 0, node.encode())),
            })
        }
        Some(ref head) if head.kind == KIND_TURN_NODE => {
            let head_node = TurnNode::decode(&head.payload).ok_or(())?;
            // 1. Exact tip replay: O(1), 0 index growth
            if !input.reset_epoch
                && head_node.turn.has_explicit_id == input.has_explicit_id
                && head_node.turn.turn_id == input.turn_id
                && head_node.turn.cum_models == input.cum_models
                && head_node.turn.failed == input.failed
            {
                let multi = head_node.turn.cum_models.len() > 1;
                let mut receipts = Vec::with_capacity(head_node.turn.emitted.len());
                for (m, delta) in &head_node.turn.emitted {
                    receipts.push(WireReceipt {
                        session: input.session.to_owned(),
                        request: claude_request_id(&head_node.turn.turn_id, multi, m),
                        model: resolve_model_name(m, input.fallback_model),
                        at_ms: input.at_ms,
                        tokens: *delta,
                        caller: caller.clone(),
                        failed: head_node.turn.failed,
                        retracted: false,
                        auto_seq: !head_node.turn.has_explicit_id,
                    });
                }
                return Ok(EvaluatedTurn::Ready {
                    receipts,
                    record: None,
                });
            }
            // 2. Monotonic forward turn in active epoch: O(1) 1-node read & 1-node write!
            if !input.reset_epoch
                && !(head_node.turn.has_explicit_id == input.has_explicit_id
                    && head_node.turn.turn_id == input.turn_id)
                && (head_node.epoch_seq == 0
                    || !bloom_may_contain(&head_node.prior_epochs_bloom, input.turn_id))
                && dominates_turn(
                    &input.cum_models,
                    input.main_tokens,
                    &head_node.turn.cum_models,
                )
            {
                let mut turn = TurnRecord {
                    turn_id: input.turn_id.to_owned(),
                    has_explicit_id: input.has_explicit_id,
                    main_tokens: input.main_tokens,
                    cum_models: input.cum_models.clone(),
                    emitted: BTreeMap::new(),
                    failed: input.failed,
                };
                let deltas = compute_turn_deltas(&turn, Some(&head_node.turn.cum_models));
                let multi = turn.cum_models.len() > 1;
                let mut receipts = Vec::with_capacity(deltas.len());
                for (m, delta) in &deltas {
                    receipts.push(WireReceipt {
                        session: input.session.to_owned(),
                        request: claude_request_id(&turn.turn_id, multi, m),
                        model: resolve_model_name(m, input.fallback_model),
                        at_ms: input.at_ms,
                        tokens: *delta,
                        caller: caller.clone(),
                        failed: turn.failed,
                        retracted: false,
                        auto_seq: !turn.has_explicit_id,
                    });
                }
                turn.emitted = deltas;
                let node = TurnNode {
                    epoch_seq: head_node.epoch_seq,
                    prior_epochs_bloom: head_node.prior_epochs_bloom,
                    turn,
                };
                return Ok(EvaluatedTurn::Ready {
                    receipts,
                    record: Some((KIND_TURN_NODE, lookup.found_off, node.encode())),
                });
            }
            Ok(EvaluatedTurn::NeedFullLedger)
        }
        _ => Ok(EvaluatedTurn::NeedFullLedger),
    }
}

#[derive(Clone)]
pub struct RemoteSource {
    harness: Harness,
    path: PathBuf,
}

impl RemoteSource {
    pub fn new(db: &Path, harness: Harness) -> Self {
        Self {
            harness,
            path: db
                .with_file_name(DIRECTORY)
                .join(format!("{}.jsonl", harness.as_str())),
        }
    }

    pub fn present(&self) -> bool {
        self.path.is_file()
    }

    pub fn index_path(&self) -> PathBuf {
        self.path.with_extension("idx")
    }

    pub fn append(&self, receipt: &Receipt) -> io::Result<()> {
        self.append_with_auto(receipt, false)
    }

    pub fn append_with_auto(&self, receipt: &Receipt, auto_seq: bool) -> io::Result<()> {
        if !receipt.valid() || self.harness == Harness::Unknown {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let dir = self.path.parent().ok_or(io::ErrorKind::InvalidInput)?;
        fs::create_dir_all(dir)?;
        let mut line = if auto_seq {
            let wire = WireReceipt {
                session: receipt.session.clone(),
                request: receipt.request.clone(),
                model: receipt.model.clone(),
                at_ms: receipt.at_ms,
                tokens: receipt.tokens,
                caller: receipt.caller.clone(),
                failed: receipt.failed,
                retracted: false,
                auto_seq: true,
            };
            serde_json::to_vec(&wire)?
        } else {
            let canonical_req = canonicalize_explicit_request(&receipt.request);
            if canonical_req == receipt.request {
                serde_json::to_vec(receipt)?
            } else {
                let mut canonical = receipt.clone();
                canonical.request = canonical_req;
                serde_json::to_vec(&canonical)?
            }
        };
        line.push(b'\n');
        let mut file = OpenOptions::new()
            .read(true)
            .append(true)
            .create(true)
            .open(&self.path)?;
        file.lock()?;
        // Separate a tail interrupted by a crashed writer from the next good record.
        if file.metadata()?.len() > 0 {
            file.seek(SeekFrom::End(-1))?;
            let mut tail = [0];
            file.read_exact(&mut tail)?;
            if tail[0] != b'\n' {
                file.write_all(b"\n")?;
            }
        }
        file.write_all(&line)
    }

    /// O(1) incremental hash-indexed atomic turn recording for Claude cumulative `modelUsage` snapshots.
    /// Does not create `remote-usage/` on disk if the turn yields zero valid receipts.
    pub fn record_claude_turn(
        &self,
        input: &ClaudeTurnInput<'_>,
    ) -> io::Result<(usize, IndexMetrics)> {
        if self.harness != Harness::Claude {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut metrics = IndexMetrics::default();
        if !self.path.exists() && input.cum_models.values().all(|t| t.total() == 0) {
            return Ok((0, metrics));
        }
        let dir = self.path.parent().ok_or(io::ErrorKind::InvalidInput)?;
        fs::create_dir_all(dir)?;
        let mut jsonl_file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&self.path)?;
        jsonl_file.lock()?;

        let mut jsonl_len = jsonl_file.metadata()?.len();
        if jsonl_len > 0 {
            jsonl_file.seek(SeekFrom::End(-1))?;
            let mut tail = [0u8; 1];
            jsonl_file.read_exact(&mut tail)?;
            metrics.bytes_read += 1;
            if tail[0] != b'\n' {
                jsonl_file.seek(SeekFrom::End(0))?;
                jsonl_file.write_all(b"\n")?;
                metrics.bytes_written += 1;
                jsonl_len += 1;
            }
        }

        let idx_path = self.index_path();
        let mut opened_idx = if jsonl_len == 0 {
            None
        } else {
            Some(
                match open_verified_index(&mut jsonl_file, jsonl_len, &idx_path, &mut metrics) {
                    Ok(pair) => pair,
                    Err(()) => rebuild_index(&mut jsonl_file, jsonl_len, &idx_path, &mut metrics)?,
                },
            )
        };

        if let Some((ref mut idx_file, ref mut hdr)) = opened_idx {
            if jsonl_len > hdr.indexed_len
                && catch_up_unindexed_tail(&mut jsonl_file, jsonl_len, idx_file, hdr, &mut metrics)
                    .is_err()
            {
                opened_idx = Some(rebuild_index(
                    &mut jsonl_file,
                    jsonl_len,
                    &idx_path,
                    &mut metrics,
                )?);
            }
        }

        let lookup = match opened_idx {
            None => SessionHeadLookup {
                slot_pos: IDX_HEADER_LEN
                    + ((fnv1a64(input.session.as_bytes()) as usize & (IDX_MIN_BUCKETS - 1)) as u64)
                        * 8,
                sess_hash: fnv1a64(input.session.as_bytes()),
                found_off: 0,
                new_other_sess_off: 0,
                other_hops: 0,
                head_rec: None,
            },
            Some((ref mut idx_file, ref hdr)) => {
                match find_session_head(idx_file, hdr, input.session, &mut metrics) {
                    Ok(lk) if lk.other_hops <= MAX_OTHER_SESSION_HOPS => lk,
                    _ => {
                        let (mut new_f, new_h) =
                            rebuild_index(&mut jsonl_file, jsonl_len, &idx_path, &mut metrics)?;
                        let lk = find_session_head(&mut new_f, &new_h, input.session, &mut metrics)
                            .unwrap_or(SessionHeadLookup {
                                slot_pos: IDX_HEADER_LEN
                                    + ((fnv1a64(input.session.as_bytes()) as usize
                                        & (new_h.bucket_count as usize - 1))
                                        as u64)
                                        * 8,
                                sess_hash: fnv1a64(input.session.as_bytes()),
                                found_off: 0,
                                new_other_sess_off: 0,
                                other_hops: 0,
                                head_rec: None,
                            });
                        opened_idx = Some((new_f, new_h));
                        lk
                    }
                }
            }
        };

        let (receipts, idx_record, final_lookup) = match try_fast_turn(input, &lookup) {
            Ok(EvaluatedTurn::Ready { receipts, record }) => (receipts, record, lookup),
            Ok(EvaluatedTurn::NeedFullLedger) | Err(()) => {
                let (mut ledger, eff_lookup) = match opened_idx {
                    None => (SessionLedger::default(), lookup),
                    Some((ref mut idx_file, ref hdr)) => match load_full_session_ledger(
                        idx_file,
                        hdr,
                        input.session,
                        &lookup,
                        &mut metrics,
                    ) {
                        Ok(l) => (l, lookup),
                        Err(()) => {
                            let (mut new_f, new_h) =
                                rebuild_index(&mut jsonl_file, jsonl_len, &idx_path, &mut metrics)?;
                            let lk =
                                find_session_head(&mut new_f, &new_h, input.session, &mut metrics)
                                    .unwrap_or(SessionHeadLookup {
                                        slot_pos: IDX_HEADER_LEN
                                            + ((fnv1a64(input.session.as_bytes()) as usize
                                                & (new_h.bucket_count as usize - 1))
                                                as u64)
                                                * 8,
                                        sess_hash: fnv1a64(input.session.as_bytes()),
                                        found_off: 0,
                                        new_other_sess_off: 0,
                                        other_hops: 0,
                                        head_rec: None,
                                    });
                            let l = load_full_session_ledger(
                                &mut new_f,
                                &new_h,
                                input.session,
                                &lk,
                                &mut metrics,
                            )
                            .unwrap_or_default();
                            opened_idx = Some((new_f, new_h));
                            (l, lk)
                        }
                    },
                };
                let (recs, delta) = ledger.apply_turn(input);
                let rec_payload = match delta {
                    LedgerDelta::Unchanged => None,
                    LedgerDelta::AppendedTip(node) => {
                        Some((KIND_TURN_NODE, eff_lookup.found_off, node.encode()))
                    }
                    LedgerDelta::MutatedInterior => {
                        Some((KIND_LEDGER_SNAPSHOT, 0, ledger.encode_binary()))
                    }
                };
                (recs, rec_payload, eff_lookup)
            }
        };

        if receipts.is_empty() {
            return Ok((0, metrics));
        }

        let mut out_bytes = Vec::with_capacity(receipts.len() * 192);
        for r in &receipts {
            if !r.valid() {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            let line = serde_json::to_vec(r)?;
            out_bytes.extend_from_slice(&line);
            out_bytes.push(b'\n');
        }

        jsonl_file.seek(SeekFrom::End(0))?;
        jsonl_file.write_all(&out_bytes)?;
        metrics.bytes_written += out_bytes.len() as u64;
        let new_jsonl_len = jsonl_len + out_bytes.len() as u64;

        let (mut idx_file, mut hdr) = match opened_idx {
            Some(pair) => pair,
            None => create_empty_index(&idx_path, &mut metrics)?,
        };

        if let Some((kind, prev_sess_off, payload)) = idx_record {
            append_session_record(
                &mut idx_file,
                &mut hdr,
                &final_lookup,
                input.session.as_bytes(),
                kind,
                prev_sess_off,
                &payload,
                &mut metrics,
            )?;
        }

        hdr.indexed_len = new_jsonl_len;
        hdr.tail_hash = compute_tail_hash(&mut jsonl_file, new_jsonl_len, &mut metrics)?;
        idx_file.seek(SeekFrom::Start(0))?;
        idx_file.write_all(&hdr.encode())?;
        metrics.bytes_written += IDX_HEADER_LEN;
        idx_file.flush()?;
        Ok((receipts.len(), metrics))
    }

    fn ingest(&self, sink: &mut dyn UsageSink, stats: &mut SyncStats) -> ModelResult<()> {
        let harness = self.harness;
        let cursor = sink.get_cursor(&cursor_key(harness, &self.path))?;
        let lines = read_new_lines(harness, &self.path, cursor.as_ref())
            .map_err(|_| tokencup_model::ModelError::Io("remote receipt read".into()))?;
        stats.files_scanned += 1;
        if lines.unchanged {
            return Ok(());
        }
        stats.files_changed += 1;
        clear_auto_seq_staging();
        let mut sessions: BTreeMap<String, SessionMeta> = BTreeMap::new();
        let mut events: Vec<UsageEvent> = Vec::with_capacity(lines.lines.len());
        let mut idx_by_id: HashMap<String, (usize, bool)> = HashMap::new();
        for line in &lines.lines {
            let Some(r) = serde_json::from_str::<WireReceipt>(line)
                .ok()
                .filter(WireReceipt::valid)
            else {
                if stats.errors.is_empty() {
                    stats.errors.push("Invalid remote receipt".into());
                }
                continue;
            };
            let session_id = format!("remote:{}", r.session);
            let raw_event_id = format!("remote/{}/{}/{}", harness.as_str(), r.session, r.request);
            let event_id = if !r.auto_seq {
                if matches!(idx_by_id.get(&raw_event_id), Some(&(_, true))) {
                    let req_eff = canonicalize_explicit_request(&r.request);
                    format!("remote/{}/{}/{}", harness.as_str(), r.session, req_eff)
                } else {
                    raw_event_id
                }
            } else {
                if let Some(&(prev_pos, false)) = idx_by_id.get(&raw_event_id) {
                    let prev_canon_req = canonicalize_explicit_request(&r.request);
                    let prev_canon_id = format!(
                        "remote/{}/{}/{}",
                        harness.as_str(),
                        r.session,
                        prev_canon_req
                    );
                    if prev_canon_id != raw_event_id && !idx_by_id.contains_key(&prev_canon_id) {
                        events[prev_pos].id = prev_canon_id.clone();
                        note_auto_seq_event(&prev_canon_id, false);
                        idx_by_id.insert(prev_canon_id, (prev_pos, false));
                        idx_by_id.remove(&raw_event_id);
                    }
                }
                raw_event_id
            };
            note_auto_seq_event(&event_id, r.auto_seq);
            if !r.retracted {
                let mut title = format!("Remote · {} · {}", harness.display_name(), r.session);
                if let Some(parent) = &r.caller {
                    title.push_str(&format!(" · via {parent}"));
                }
                let trunc_title = Some(crate::common::truncate_title(&title, 120));
                match sessions.get_mut(&session_id) {
                    Some(meta) => {
                        meta.started_ms = meta.started_ms.min(r.at_ms);
                        meta.last_active_ms = meta.last_active_ms.max(r.at_ms);
                        meta.title = trunc_title;
                    }
                    None => {
                        sessions.insert(
                            session_id.clone(),
                            SessionMeta {
                                harness,
                                session_id: session_id.clone(),
                                cwd: None,
                                project_id: None,
                                git_branch: None,
                                title: trunc_title,
                                started_ms: r.at_ms,
                                last_active_ms: r.at_ms,
                                source_path: None,
                            },
                        );
                    }
                }
            }
            let ev = UsageEvent {
                id: event_id,
                session_id,
                harness,
                model: r.model,
                ts_ms: r.at_ms,
                tokens: r.tokens,
                cwd: None,
                project_id: None,
                git_branch: None,
                cost_usd: None,
                latency_ms: None,
                ttft_ms: None,
                timing_estimated: false,
                tool_calls: 0,
                tool_names: vec![],
                is_error: r.failed,
                capture: Default::default(),
                is_subagent: false,
            };
            if let Some(&(pos, _)) = idx_by_id.get(&ev.id) {
                idx_by_id.insert(ev.id.clone(), (pos, r.auto_seq));
                events[pos] = ev;
            } else {
                idx_by_id.insert(ev.id.clone(), (events.len(), r.auto_seq));
                events.push(ev);
            }
        }
        for (_, meta) in sessions {
            sink.upsert_session(meta)?;
            stats.sessions_upserted += 1;
        }
        if !events.is_empty() {
            stats.events_inserted = sink.insert_events(events)?;
        }
        sink.set_cursor(lines.into_cursor())
    }
}

impl UsageSource for RemoteSource {
    fn harness(&self) -> Harness {
        self.harness
    }
    fn watch_roots(&self) -> Vec<PathBuf> {
        vec![self.path.clone()]
    }
    fn sync(&self, sink: &mut dyn UsageSink) -> SyncStats {
        let mut stats = SyncStats::default();
        if self.ingest(sink, &mut stats).is_err() {
            stats.errors.push("Could not ingest remote usage".into());
        }
        stats
    }
}
