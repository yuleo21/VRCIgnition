use crate::relay::RelayMode;

/// Runtime state that must survive switching between the GUI and the
/// lower-memory headless process. Child processes stay alive when the GUI
/// exits, so their PIDs are adopted by the next process instead of launched
/// again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeHandoff {
    pub relay_mode: Option<RelayMode>,
    pub processes: Vec<(u64, u32, Option<String>)>,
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
                format!("{id}:{pid}:{}", job_name.as_deref().unwrap_or_default())
            })
            .collect::<Vec<_>>()
            .join(",");
        format!("{relay}|{processes}")
    }

    pub fn decode(value: &str) -> Result<Self, String> {
        let (relay, processes) = value
            .split_once('|')
            .ok_or_else(|| "invalid handoff state".to_string())?;
        let relay_mode = match relay {
            "off" => None,
            "fixed" => Some(RelayMode::Fixed),
            "fallback" => Some(RelayMode::OscQueryFallback),
            _ => return Err("invalid relay mode in handoff state".to_string()),
        };

        let mut adopted: Vec<(u64, u32, Option<String>)> = Vec::new();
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
                let id = id
                    .parse::<u64>()
                    .map_err(|_| "invalid app ID in handoff state".to_string())?;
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
        })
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
    fn handoff_round_trips_relay_and_processes() {
        let handoff = RuntimeHandoff {
            relay_mode: Some(RelayMode::OscQueryFallback),
            processes: vec![
                (1, 1234, Some("Local\\VRCIgnitionJob_1_1234_42".to_string())),
                (u64::MAX, 5678, None),
            ],
        };
        assert_eq!(RuntimeHandoff::decode(&handoff.encode()), Ok(handoff));
    }

    #[test]
    fn handoff_rejects_malformed_or_duplicate_processes() {
        assert!(RuntimeHandoff::decode("fixed").is_err());
        assert!(RuntimeHandoff::decode("unknown|").is_err());
        assert!(RuntimeHandoff::decode("off|1:0").is_err());
        assert!(RuntimeHandoff::decode("off|1:2,1:3").is_err());
        assert!(RuntimeHandoff::decode("off|1:2:Global\\OtherJob").is_err());
        assert_eq!(
            RuntimeHandoff::decode("off|1:2").unwrap().processes,
            vec![(1, 2, None)]
        );
    }
}
