use crate::relay::RelayMode;

/// Stable identity for a process handed between the GUI and headless
/// runtimes. Destination IDs come from the saved config, not list position.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandoffEntryId {
    Destination(String),
    VrChat,
}

/// Runtime state that must survive switching between the GUI and the
/// lower-memory headless process. Child processes stay alive when the GUI
/// exits, so their PIDs are adopted by the next process instead of launched
/// again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeHandoff {
    pub relay_mode: Option<RelayMode>,
    pub processes: Vec<(HandoffEntryId, u32, Option<String>)>,
    /// A first-run tray notice the sending process still owes the
    /// user (the persisted record is config's tray_notice_shown):
    /// the receiving process shows it on its own tray icon instead.
    /// Encoded only when set, so a payload without it keeps the
    /// original form and decodes as not pending.
    pub tray_notice_pending: bool,
}

impl RuntimeHandoff {
    pub fn encode(&self) -> String {
        let relay = match self.relay_mode {
            None => "off",
            Some(RelayMode::Fixed) => "fixed",
            Some(RelayMode::OscQueryFallback) => "fallback",
        };
        let processes = self
            .processes
            .iter()
            .map(|(id, pid, job_name)| {
                format!(
                    "{}:{pid}:{}",
                    encode_entry_id(id),
                    job_name.as_deref().unwrap_or_default()
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        let mut encoded = format!("{relay}|{processes}");
        if self.tray_notice_pending {
            encoded.push_str("|n");
        }
        encoded
    }

    pub fn decode(value: &str) -> Result<Self, String> {
        let (relay, rest) = value
            .split_once('|')
            .ok_or_else(|| "invalid handoff state".to_string())?;
        let (processes, tray_notice_pending) = match rest.split_once('|') {
            Some((processes, "n")) => (processes, true),
            Some(_) => return Err("invalid tray notice flag in handoff state".to_string()),
            None => (rest, false),
        };
        let relay_mode = match relay {
            "off" => None,
            "fixed" => Some(RelayMode::Fixed),
            "fallback" => Some(RelayMode::OscQueryFallback),
            _ => return Err("invalid relay mode in handoff state".to_string()),
        };

        let mut adopted: Vec<(HandoffEntryId, u32, Option<String>)> = Vec::new();
        if !processes.is_empty() {
            for entry in processes.split(',') {
                let mut fields = entry.splitn(3, ':');
                let id = fields
                    .next()
                    .ok_or_else(|| "invalid process entry in handoff state".to_string())?;
                let pid = fields
                    .next()
                    .ok_or_else(|| "invalid process entry in handoff state".to_string())?;
                let job_name = match fields.next() {
                    None | Some("") => None,
                    Some(name) if valid_job_name(name) => Some(name.to_string()),
                    Some(_) => return Err("invalid job name in handoff state".to_string()),
                };
                let id = decode_entry_id(id)
                    .ok_or_else(|| "invalid app ID in handoff state".to_string())?;
                let pid = pid
                    .parse::<u32>()
                    .ok()
                    .filter(|pid| *pid != 0)
                    .ok_or_else(|| "invalid process ID in handoff state".to_string())?;
                if adopted.iter().any(|(existing_id, _, _)| *existing_id == id) {
                    return Err("duplicate app ID in handoff state".to_string());
                }
                adopted.push((id, pid, job_name));
            }
        }

        Ok(Self {
            relay_mode,
            processes: adopted,
            tray_notice_pending,
        })
    }
}

/// Converts launcher runtime IDs to stable config IDs before serializing a
/// handoff. Unmatched processes are omitted rather than being attached to a
/// different destination by its current list position.
pub fn stable_processes(
    processes: Vec<(u64, u32, Option<String>)>,
    vrchat_runtime_id: u64,
    destination_ids: &[(u64, String)],
) -> Vec<(HandoffEntryId, u32, Option<String>)> {
    processes
        .into_iter()
        .filter_map(|(runtime_id, pid, job_name)| {
            let entry_id = if runtime_id == vrchat_runtime_id {
                Some(HandoffEntryId::VrChat)
            } else {
                destination_ids
                    .iter()
                    .find(|(id, _)| *id == runtime_id)
                    .map(|(_, config_id)| HandoffEntryId::Destination(config_id.clone()))
            }?;
            Some((entry_id, pid, job_name))
        })
        .collect()
}

/// Resolves a stable handoff ID against the destination IDs in the current
/// config and returns the runtime ID used by this process.
pub fn runtime_id_for_entry(
    entry_id: &HandoffEntryId,
    vrchat_runtime_id: u64,
    destination_ids: &[(String, u64)],
) -> Option<u64> {
    match entry_id {
        HandoffEntryId::VrChat => Some(vrchat_runtime_id),
        HandoffEntryId::Destination(config_id) => destination_ids
            .iter()
            .find(|(id, _)| id == config_id)
            .map(|(_, runtime_id)| *runtime_id),
    }
}

fn encode_entry_id(id: &HandoffEntryId) -> String {
    match id {
        HandoffEntryId::VrChat => "v".to_string(),
        HandoffEntryId::Destination(config_id) => {
            const HEX: &[u8; 16] = b"0123456789abcdef";
            let mut encoded = String::with_capacity(1 + config_id.len() * 2);
            encoded.push('d');
            for byte in config_id.bytes() {
                encoded.push(HEX[usize::from(byte >> 4)] as char);
                encoded.push(HEX[usize::from(byte & 0x0f)] as char);
            }
            encoded
        }
    }
}

fn decode_entry_id(encoded: &str) -> Option<HandoffEntryId> {
    if encoded == "v" {
        return Some(HandoffEntryId::VrChat);
    }
    let hex = encoded.strip_prefix('d')?;
    if hex.is_empty() || hex.len() % 2 != 0 {
        return None;
    }
    let mut bytes = Vec::with_capacity(hex.len() / 2);
    for pair in hex.as_bytes().chunks_exact(2) {
        let high = hex_digit(pair[0])?;
        let low = hex_digit(pair[1])?;
        bytes.push((high << 4) | low);
    }
    let config_id = String::from_utf8(bytes).ok()?;
    (!config_id.is_empty()).then_some(HandoffEntryId::Destination(config_id))
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn valid_job_name(name: &str) -> bool {
    name.strip_prefix("Local\\VRCIgnitionJob_")
        .is_some_and(|suffix| {
            !suffix.is_empty()
                && suffix
                    .chars()
                    .all(|character| character.is_ascii_alphanumeric() || character == '_')
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handoff_round_trips_stable_ids_and_processes() {
        let handoff = RuntimeHandoff {
            relay_mode: Some(RelayMode::OscQueryFallback),
            processes: vec![
                (
                    HandoffEntryId::Destination("app-1".to_string()),
                    1234,
                    Some("Local\\VRCIgnitionJob_1_1234_42".to_string()),
                ),
                (HandoffEntryId::VrChat, 5678, None),
                (
                    HandoffEntryId::Destination("custom,:| 日本".to_string()),
                    9012,
                    None,
                ),
            ],
            tray_notice_pending: true,
        };
        assert_eq!(RuntimeHandoff::decode(&handoff.encode()), Ok(handoff));
    }

    #[test]
    fn handoff_without_the_notice_segment_decodes_as_not_pending() {
        // Payloads written before the flag existed keep the
        // original two-segment form.
        let handoff = RuntimeHandoff::decode("fixed|d6170702d31:456").unwrap();
        assert!(!handoff.tray_notice_pending);
        assert_eq!(
            handoff.processes,
            vec![(HandoffEntryId::Destination("app-1".to_string()), 456, None)]
        );
        assert!(!RuntimeHandoff::decode("off|").unwrap().tray_notice_pending);
    }

    #[test]
    fn handoff_rejects_an_unknown_notice_segment() {
        assert!(RuntimeHandoff::decode("off||x").is_err());
        assert!(RuntimeHandoff::decode("off|d6170702d31:2|yes").is_err());
    }

    #[test]
    fn stable_ids_survive_reorder_and_deletion() {
        // The GUI assigned runtime ID 3 to app-c before app-b was deleted
        // and the list was reordered. The next process has app-c at index 0.
        let gui_ids = vec![
            (1, "app-a".to_string()),
            (2, "app-b".to_string()),
            (3, "app-c".to_string()),
        ];
        let handoff = stable_processes(vec![(3, 4321, None)], u64::MAX, &gui_ids);
        assert_eq!(
            handoff,
            vec![(HandoffEntryId::Destination("app-c".to_string()), 4321, None)]
        );

        let reordered_ids = vec![("app-c".to_string(), 1), ("app-a".to_string(), 2)];
        assert_eq!(
            runtime_id_for_entry(&handoff[0].0, u64::MAX, &reordered_ids),
            Some(1)
        );
        assert_eq!(
            runtime_id_for_entry(
                &HandoffEntryId::Destination("app-b".to_string()),
                u64::MAX,
                &reordered_ids
            ),
            None
        );
    }

    #[test]
    fn handoff_rejects_malformed_or_duplicate_processes() {
        assert!(RuntimeHandoff::decode("fixed").is_err());
        assert!(RuntimeHandoff::decode("unknown|").is_err());
        assert!(RuntimeHandoff::decode("off|d:2").is_err());
        assert!(RuntimeHandoff::decode("off|d6170702d31:0").is_err());
        assert!(RuntimeHandoff::decode("off|d6170702d31:2,d6170702d31:3").is_err());
        assert!(RuntimeHandoff::decode("off|d6170702d31:2:Global\\OtherJob").is_err());
        assert_eq!(
            RuntimeHandoff::decode("off|d6170702d31:2")
                .unwrap()
                .processes,
            vec![(HandoffEntryId::Destination("app-1".to_string()), 2, None)]
        );
    }
}
