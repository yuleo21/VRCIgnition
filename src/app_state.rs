//! Pure list-state helpers for the app list: folder moves, reordering,
//! delete/restore, and id selection. They operate on plain data only,
//! so they are unit-tested here without the UI.

use crate::app::DestinationEntry;
use crate::config::DestinationConfig;

/// The folder a destination is displayed under. A stored name that is
/// not in the folder list counts as ungrouped.
pub fn effective_folder<'a>(folders: &'a [String], cfg: &DestinationConfig) -> Option<&'a str> {
    if cfg.folder.is_empty() {
        None
    } else {
        folders
            .iter()
            .find(|f| *f == &cfg.folder)
            .map(String::as_str)
    }
}

/// Moves a destination to the target folder (None = Ungrouped). A stored
/// or target name that is not in the folder list counts as ungrouped.
/// Returns true when the destination's folder actually changed.
pub fn move_destination_to_folder(
    destinations: &mut [DestinationEntry],
    folders: &[String],
    id: u64,
    target: Option<&str>,
) -> bool {
    let normalized = |name: &str| -> Option<String> {
        if name.is_empty() {
            None
        } else {
            folders
                .iter()
                .find(|f| f.as_str() == name)
                .map(|f| f.to_string())
        }
    };
    let target = target.and_then(normalized);
    let Some(entry) = destinations.iter_mut().find(|d| d.id == id) else {
        return false;
    };
    if normalized(&entry.config.folder) == target {
        return false;
    }
    entry.config.folder = target.unwrap_or_default();
    true
}

/// Swaps a destination with the neighbor `delta` positions away in the
/// list. Returns false at the ends of the list or for an unknown id.
pub fn move_destination(destinations: &mut [DestinationEntry], id: u64, delta: i32) -> bool {
    let Some(idx) = destinations.iter().position(|d| d.id == id) else {
        return false;
    };
    let target = idx as i64 + i64::from(delta);
    if target < 0 || target as usize >= destinations.len() {
        return false;
    }
    destinations.swap(idx, target as usize);
    true
}
/// The index a deleted entry is restored at: its original position, or
/// the end of the list when the list has shrunk since the delete.
pub fn restore_index(original: usize, len: usize) -> usize {
    original.min(len)
}

/// Re-inserts a deleted destination at its original index (clamped to
/// the current list length) under a fresh id.
pub fn restore_deleted(
    destinations: &mut Vec<DestinationEntry>,
    cfg: DestinationConfig,
    index: usize,
    id: u64,
) {
    let at = restore_index(index, destinations.len());
    destinations.insert(at, DestinationEntry::from_config(id, cfg));
}
pub fn selected_entry_ids(destinations: &[DestinationEntry]) -> Vec<u64> {
    destinations
        .iter()
        .filter(|d| d.selected)
        .map(|d| d.id)
        .collect()
}

/// Ids of the apps flagged "Start on launch", in list order.
pub fn start_on_launch_ids(destinations: &[DestinationEntry]) -> Vec<u64> {
    destinations
        .iter()
        .filter(|d| d.config.start_on_launch)
        .map(|d| d.id)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selected_entry_ids_returns_only_selected_in_order() {
        let mut entries: Vec<DestinationEntry> = (1..=4)
            .map(|id| DestinationEntry::from_config(id, DestinationConfig::default()))
            .collect();
        entries[1].selected = true;
        entries[3].selected = true;
        assert_eq!(selected_entry_ids(&entries), vec![2, 4]);
    }

    #[test]
    fn selected_entry_ids_empty_when_nothing_selected() {
        let entries: Vec<DestinationEntry> = (1..=2)
            .map(|id| DestinationEntry::from_config(id, DestinationConfig::default()))
            .collect();
        assert!(selected_entry_ids(&entries).is_empty());
    }

    #[test]
    fn move_destination_to_folder_moves_and_ungroups() {
        let folders = vec!["Streaming".to_string(), "Avatars".to_string()];
        let mut entries: Vec<DestinationEntry> = (1..=2)
            .map(|id| DestinationEntry::from_config(id, DestinationConfig::default()))
            .collect();

        assert!(move_destination_to_folder(
            &mut entries,
            &folders,
            1,
            Some("Streaming")
        ));
        assert_eq!(entries[0].config.folder, "Streaming");
        assert_eq!(entries[1].config.folder, "");

        assert!(move_destination_to_folder(&mut entries, &folders, 1, None));
        assert_eq!(entries[0].config.folder, "");
    }

    #[test]
    fn move_destination_to_current_folder_is_noop() {
        let folders = vec!["Streaming".to_string()];
        let mut cfg = DestinationConfig::default();
        cfg.folder = "Streaming".to_string();
        let mut entries = vec![DestinationEntry::from_config(1, cfg)];
        assert!(!move_destination_to_folder(
            &mut entries,
            &folders,
            1,
            Some("Streaming")
        ));
        assert_eq!(entries[0].config.folder, "Streaming");

        // Ungrouped onto Ungrouped is also a no-op, as is an unknown id.
        let mut entries: Vec<DestinationEntry> =
            vec![DestinationEntry::from_config(2, DestinationConfig::default())];
        assert!(!move_destination_to_folder(&mut entries, &folders, 2, None));
        assert!(!move_destination_to_folder(
            &mut entries,
            &folders,
            99,
            Some("Streaming")
        ));
    }

    #[test]
    fn move_destination_swaps_with_neighbor() {
        let mut entries: Vec<DestinationEntry> = (1..=3)
            .map(|id| DestinationEntry::from_config(id, DestinationConfig::default()))
            .collect();
        let ids = |entries: &[DestinationEntry]| {
            entries.iter().map(|e| e.id).collect::<Vec<u64>>()
        };

        assert!(move_destination(&mut entries, 2, -1));
        assert_eq!(ids(&entries), vec![2, 1, 3]);

        assert!(move_destination(&mut entries, 2, 1));
        assert_eq!(ids(&entries), vec![1, 2, 3]);

        assert!(move_destination(&mut entries, 2, 1));
        assert_eq!(ids(&entries), vec![1, 3, 2]);
    }

    #[test]
    fn move_destination_at_ends_is_noop() {
        let mut entries: Vec<DestinationEntry> = (1..=3)
            .map(|id| DestinationEntry::from_config(id, DestinationConfig::default()))
            .collect();
        assert!(!move_destination(&mut entries, 1, -1));
        assert!(!move_destination(&mut entries, 3, 1));
        assert!(!move_destination(&mut entries, 99, 1));
        let ids: Vec<u64> = entries.iter().map(|e| e.id).collect();
        assert_eq!(ids, vec![1, 2, 3]);
    }

    #[test]
    fn restore_index_clamps_to_list_length() {
        assert_eq!(restore_index(0, 3), 0);
        assert_eq!(restore_index(2, 3), 2);
        assert_eq!(restore_index(3, 3), 3);
        assert_eq!(restore_index(5, 3), 3);
        assert_eq!(restore_index(1, 0), 0);
    }

    #[test]
    fn restore_deleted_reinserts_at_original_index_with_settings() {
        let mut entries: Vec<DestinationEntry> = (1..=3)
            .map(|id| DestinationEntry::from_config(id, DestinationConfig::default()))
            .collect();
        let removed = entries.remove(1);
        let mut cfg = removed.config.clone();
        cfg.name = "Restored".to_string();
        cfg.folder = "Streaming".to_string();

        restore_deleted(&mut entries, cfg, 1, 42);
        let ids: Vec<u64> = entries.iter().map(|e| e.id).collect();
        assert_eq!(ids, vec![1, 42, 3]);
        assert_eq!(entries[1].config.name, "Restored");
        assert_eq!(entries[1].config.folder, "Streaming");
    }

    #[test]
    fn restore_deleted_appends_when_list_shrank() {
        let mut entries: Vec<DestinationEntry> =
            vec![DestinationEntry::from_config(1, DestinationConfig::default())];
        restore_deleted(&mut entries, DestinationConfig::default(), 7, 42);
        let ids: Vec<u64> = entries.iter().map(|e| e.id).collect();
        assert_eq!(ids, vec![1, 42]);
    }

    #[test]
    fn start_on_launch_ids_returns_flagged_in_order() {
        let mut entries: Vec<DestinationEntry> = (1..=4)
            .map(|id| DestinationEntry::from_config(id, DestinationConfig::default()))
            .collect();
        assert!(start_on_launch_ids(&entries).is_empty());
        entries[2].config.start_on_launch = true;
        entries[0].config.start_on_launch = true;
        assert_eq!(start_on_launch_ids(&entries), vec![1, 3]);
    }
}
