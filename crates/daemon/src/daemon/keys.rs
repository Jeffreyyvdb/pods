//! The proximity keys of each pair kept in `keys.json` beside the state file, owner only.

use std::fmt;
use std::path::{Path, PathBuf};

use pods_core::link::SavedKeys;
use pods_proto::addr::BdAddr;
use pods_proto::keys::{KEY_LEN, Key, ProximityKeys};
use serde_json::{Map, Value};
use tokio::sync::mpsc;
use tokio::sync::mpsc::error::TrySendError;
use tokio::task::spawn_blocking;
use zeroize::Zeroizing;

use super::{legacy_conf::LegacyConf, log, owner_file};

mod legacy;

pub(super) const FILE_NAME: &str = "keys.json";

/// The link machine has one active device and asks once per link, so a second pair waits only while the first is written.
const QUEUE: usize = 2;

const QUEUE_FULL: &str = "keys: the writer is behind; this pair is not stored";

const DEVICE_UNREADABLE: &str =
    "keys: the saved device is not 12 hex digits; wear connect waits for the next key reply";

const IDENTITY: &str = "identity";

const PAYLOAD: &str = "payload";

const DEVICE: &str = "device";

/// The other pairs, the last linked first; a daemon without them reads the first pair alone.
const OTHERS: &str = "others";

const HEX_RADIX: u32 = 16;

const ADDRESS_LEN: usize = 6;

/// Holds one pair's keys and device, and its share of the list, without reallocating the buffer and leaving a copy behind.
const TEXT_CAPACITY: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FileError {
    NotAnObject,
    Identity,
    Payload,
}

impl fmt::Display for FileError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::NotAnObject => "not a JSON object",
            Self::Identity => "no identity key of 32 hex digits",
            Self::Payload => "no payload key of 32 hex digits",
        })
    }
}

/// Loads keys at startup and reports unusable files without printing their contents.
pub(super) fn load(path: &Path, legacy: &LegacyConf<'_>) -> Vec<SavedKeys> {
    let reason = match owner_file::read_private(path) {
        Ok(None) => return Vec::from_iter(legacy::import(path, legacy)),
        Ok(Some(bytes)) => match parse(&Zeroizing::new(bytes)) {
            Ok(pairs) => return pairs,
            Err(error) => error.to_string(),
        },
        Err(error) => error.to_string(),
    };
    log(&format!("keys: cannot read {}: {reason}", path.display()));
    Vec::new()
}

/// The one place the queue's bound is set.
pub(super) fn queue() -> (mpsc::Sender<SavedKeys>, mpsc::Receiver<SavedKeys>) {
    mpsc::channel(QUEUE)
}

/// Queues `keys` without waiting; a full queue drops the pair with a log line.
pub(super) fn offer(pairs: &mpsc::Sender<SavedKeys>, keys: SavedKeys) {
    // A closed queue is a writer that already stopped, which only a stopping daemon has.
    if let Err(TrySendError::Full(_)) = pairs.try_send(keys) {
        log(QUEUE_FULL);
    }
}

/// Writes the pairs when a reply changes them or their order; a failed write keeps the old ones, so the next reply tries again.
pub(super) async fn follow(
    mut pairs: mpsc::Receiver<SavedKeys>,
    path: PathBuf,
    mut stored: Vec<SavedKeys>,
) {
    while let Some(keys) = pairs.recv().await {
        if stored.first() == Some(&keys) {
            continue;
        }
        let mut kept = stored.clone();
        keys.keep_first(&mut kept);
        let target = path.clone();
        let written = spawn_blocking(move || {
            let result = owner_file::write(&target, render(&kept).as_bytes());
            (kept, result)
        });
        match written.await {
            Ok((kept, Ok(()))) => stored = kept,
            Ok((_, Err(error))) => log(&format!("keys: cannot write {}: {error}", path.display())),
            Err(error) => log(&format!("keys: the write did not finish: {error}")),
        }
    }
}

/// A line with the first pair's two 32-digit keys and, if known, its device as 12 hex digits, then the other pairs in a list.
fn render(pairs: &[SavedKeys]) -> Zeroizing<String> {
    let capacity = TEXT_CAPACITY.saturating_mul(pairs.len());
    let mut text = Zeroizing::new(String::with_capacity(capacity));
    let Some((first, others)) = pairs.split_first() else {
        return text;
    };
    push_pair(&mut text, first);
    if !others.is_empty() {
        // Inside the first pair's object, so its closing brace moves to the end.
        text.pop();
        text.push_str(",\"");
        text.push_str(OTHERS);
        text.push_str("\":[");
        for (at, other) in others.iter().enumerate() {
            if at > 0 {
                text.push(',');
            }
            push_pair(&mut text, other);
        }
        text.push_str("]}");
    }
    text.push('\n');
    text
}

fn push_pair(text: &mut String, saved: &SavedKeys) {
    text.push('{');
    push_entry(text, IDENTITY, saved.keys.identity.expose());
    text.push(',');
    push_entry(text, PAYLOAD, saved.keys.payload.expose());
    if let Some(device) = saved.device {
        text.push(',');
        push_entry(text, DEVICE, &device.octets());
    }
    text.push('}');
}

fn push_entry(text: &mut String, name: &str, bytes: &[u8]) {
    text.push('"');
    text.push_str(name);
    text.push_str("\":\"");
    for byte in bytes {
        let byte = u32::from(*byte);
        text.extend(char::from_digit(byte / HEX_RADIX, HEX_RADIX));
        text.extend(char::from_digit(byte % HEX_RADIX, HEX_RADIX));
    }
    text.push('"');
}

// Sample input: `{"identity":"5ac30f9621e87b44d019a63e82f56cb7","payload":"9d0471ea38cf568b12fe67a02db943c8","device":"0a1b2c3d4e5f"}`, device optional, `"others":[{..}]` with more pairs optional; one that cannot be read is left out.
fn parse(bytes: &[u8]) -> Result<Vec<SavedKeys>, FileError> {
    let Ok(Value::Object(mut fields)) = serde_json::from_slice(bytes) else {
        return Err(FileError::NotAnObject);
    };
    let others = fields.remove(OTHERS);
    let mut pairs = vec![parse_pair(fields)?];
    if let Some(Value::Array(others)) = others {
        for other in others {
            if let Value::Object(fields) = other
                && let Ok(saved) = parse_pair(fields)
            {
                pairs.push(saved);
            }
        }
    }
    Ok(pairs)
}

fn parse_pair(mut fields: Map<String, Value>) -> Result<SavedKeys, FileError> {
    // Both taken before either is checked, so a refused identity never drops the payload digits unwiped.
    let identity = hex_field::<KEY_LEN>(fields.remove(IDENTITY));
    let payload = hex_field::<KEY_LEN>(fields.remove(PAYLOAD));
    let device_field = fields.remove(DEVICE);
    let device_present = device_field.is_some();
    let device = hex_field::<ADDRESS_LEN>(device_field).map(|bytes| BdAddr::from(*bytes));
    if device_present && device.is_none() {
        log(DEVICE_UNREADABLE);
    }
    Ok(SavedKeys {
        keys: ProximityKeys {
            identity: Key::from_bytes(*identity.ok_or(FileError::Identity)?),
            payload: Key::from_bytes(*payload.ok_or(FileError::Payload)?),
        },
        device,
    })
}

/// Sample input: `"5ac30f9621e87b44d019a63e82f56cb7"`, exactly two hex digits per byte.
fn hex_field<const LEN: usize>(field: Option<Value>) -> Option<Zeroizing<[u8; LEN]>> {
    let Some(Value::String(digits)) = field else {
        return None;
    };
    let digits = Zeroizing::new(digits);
    let (pairs, extra) = digits.as_bytes().as_chunks::<2>();
    if pairs.len() != LEN || !extra.is_empty() {
        return None;
    }
    let mut bytes = Zeroizing::new([0_u8; LEN]);
    for (byte, &[high, low]) in bytes.iter_mut().zip(pairs) {
        let high = char::from(high).to_digit(HEX_RADIX)?;
        let low = char::from(low).to_digit(HEX_RADIX)?;
        *byte = u8::try_from(high.checked_mul(HEX_RADIX)?.checked_add(low)?).ok()?;
    }
    Some(bytes)
}

#[cfg(test)]
mod tests;
