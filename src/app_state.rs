//! Pure list-state helpers for the app list: folder moves, reordering,
//! delete/restore, and id selection. They operate on plain data only,
//! so they are unit-tested here without the UI.

use crate::config::{DestinationConfig, VrchatProfile};
use crate::model::DestinationEntry;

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

/// Moves a destination so it sits immediately before (or after)
/// another destination, adopting the target's folder. This is what a
/// grip drop on a row applies: reordering and a folder change in one
/// gesture. Returns false when either id is unknown, the two are the
/// same, or the entry already sits exactly where the drop would put
/// it (same neighbor on the requested side, same folder).
pub fn move_destination_next_to(
    destinations: &mut Vec<DestinationEntry>,
    folders: &[String],
    dragged_id: u64,
    target_id: u64,
    before: bool,
) -> bool {
    if dragged_id == target_id {
        return false;
    }
    let Some(from) = destinations.iter().position(|d| d.id == dragged_id) else {
        return false;
    };
    let Some(target_idx) = destinations.iter().position(|d| d.id == target_id) else {
        return false;
    };
    // Adopt the target's folder as displayed: a stored name that is
    // not in the folder list counts as ungrouped. The dragged
    // entry's folder is compared as displayed too, so an entry with
    // a stale stored name already sitting in place is a no-op
    // instead of a folder rewrite to the same effective folder.
    let target_folder = effective_folder(folders, &destinations[target_idx].config)
        .unwrap_or_default()
        .to_string();
    let dragged_folder = effective_folder(folders, &destinations[from].config)
        .unwrap_or_default()
        .to_string();
    let already_there = dragged_folder == target_folder
        && if before {
            from + 1 == target_idx
        } else {
            from == target_idx + 1
        };
    if already_there {
        return false;
    }
    let mut entry = destinations.remove(from);
    entry.config.folder = target_folder;
    let target_idx = destinations
        .iter()
        .position(|d| d.id == target_id)
        .expect("target entry still present after removing another entry");
    let insert_at = if before { target_idx } else { target_idx + 1 };
    destinations.insert(insert_at, entry);
    true
}

/// Swaps two destinations by id, wherever they sit in the list. The
/// up/down buttons act on the visible section's neighbors, which are
/// not necessarily adjacent in the flat list when folders interleave.
/// Returns false when either id is unknown or both name the same
/// entry.
pub fn swap_destinations(destinations: &mut [DestinationEntry], a: u64, b: u64) -> bool {
    if a == b {
        return false;
    }
    let Some(ia) = destinations.iter().position(|d| d.id == a) else {
        return false;
    };
    let Some(ib) = destinations.iter().position(|d| d.id == b) else {
        return false;
    };
    destinations.swap(ia, ib);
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

/// How many deleted apps the undo stack keeps. A delete past the cap
/// drops the oldest entry, which can no longer be restored.
pub const DELETED_STACK_CAP: usize = 5;

/// One deletion the undo button can restore: an app, a launch
/// preset, or a folder, each with the position it was deleted
/// from. A folder also records the ids of the apps that belonged
/// to it, so the restore can put them back; an app the user has
/// since moved into another folder is left where it is.
#[derive(Clone, Debug)]
pub enum DeletedItem {
    App(DestinationConfig, usize),
    Preset(VrchatProfile, usize),
    Folder(String, usize, Vec<String>),
}

/// Pushes a deletion onto the undo stack, newest last. When the
/// push passes the cap, the oldest entry falls off and is returned:
/// it can no longer be restored, so when it is an app the caller
/// prunes its profile references at that moment.
pub fn push_deleted(stack: &mut Vec<DeletedItem>, entry: DeletedItem) -> Option<DeletedItem> {
    stack.push(entry);
    if stack.len() > DELETED_STACK_CAP {
        Some(stack.remove(0))
    } else {
        None
    }
}

/// The (id, name) of the undo stack entry holding `app_id`, for the
/// preset logs that name a deleted app. Only app entries match;
/// presets and folders hold no app ids.
pub fn deleted_stack_entry<'a>(
    stack: &'a [DeletedItem],
    app_id: &str,
) -> Option<(&'a str, &'a str)> {
    stack.iter().find_map(|item| match item {
        DeletedItem::App(cfg, _) if cfg.id == app_id => Some((cfg.id.as_str(), cfg.name.as_str())),
        _ => None,
    })
}
pub fn selected_entry_ids(destinations: &[DestinationEntry]) -> Vec<u64> {
    destinations
        .iter()
        .filter(|d| d.selected)
        .map(|d| d.id)
        .collect()
}

/// An index into a list after the element at `removed` was taken
/// out: an index past the gap shifts down by one, the removed index
/// itself becomes None, and earlier indexes are unchanged.
pub fn index_after_removal(index: Option<usize>, removed: usize) -> Option<usize> {
    match index {
        Some(i) if i == removed => None,
        Some(i) if i > removed => Some(i - 1),
        other => other,
    }
}

/// Removes one app id from every profile's start set. Used when a
/// deleted app falls off the undo stack: the app can no longer be
/// restored, so its profile
/// references end at that moment instead of lingering until a save
/// prunes them (a new app could be handed the freed id in between
/// and silently join the profiles). Returns how many references
/// were removed.
pub fn prune_profile_app_id(profiles: &mut [VrchatProfile], app_id: &str) -> usize {
    let mut removed = 0;
    for profile in profiles.iter_mut() {
        let before = profile.app_ids.len();
        profile.app_ids.retain(|id| id != app_id);
        removed += before - profile.app_ids.len();
    }
    removed
}

/// Applies one app checkbox in a preset's start set: selecting
/// adds the id (once), deselecting removes it. Returns whether the
/// set changed. The preset editor's checkboxes go through here so
/// each app toggles on its own id only.
pub fn toggle_profile_app_id(app_ids: &mut Vec<String>, dest_id: &str, selected: bool) -> bool {
    if selected {
        if app_ids.iter().any(|id| id == dest_id) {
            false
        } else {
            app_ids.push(dest_id.to_string());
            true
        }
    } else {
        let before = app_ids.len();
        app_ids.retain(|id| id != dest_id);
        app_ids.len() != before
    }
}

/// The ids in a preset's start set that no longer name a registered
/// app, in the preset's order. Saved presets are pruned to existing
/// apps, so a stale id shows up only between an app's removal and
/// the next save, or in a hand-edited config; a preset launch logs
/// these instead of dropping them silently.
pub fn missing_preset_app_ids(app_ids: &[String], existing_ids: &[&str]) -> Vec<String> {
    let existing: std::collections::HashSet<&str> = existing_ids.iter().copied().collect();
    app_ids
        .iter()
        .filter(|id| !existing.contains(id.as_str()))
        .cloned()
        .collect()
}

/// The advertised address the GUI's warnings work from: the override
/// text itself when it already parses as an IPv4 address (a string
/// parse only, so an edit that has not lost focus yet still shows
/// its own value), otherwise the cached resolution. Resolving an
/// empty or invalid override probes the network, so that stays on
/// the cache's refresh points and never happens here.
pub fn display_advertised_ip(
    override_text: &str,
    cached: std::net::Ipv4Addr,
) -> std::net::Ipv4Addr {
    match override_text.trim().parse::<std::net::Ipv4Addr>() {
        Ok(ip) => ip,
        Err(_) => cached,
    }
}

/// Renders one start-set id for the preset logs. When the id is
/// an app currently held by the delete undo stack, its name is
/// appended: the id alone cannot be traced back once the app is
/// gone, but the just-deleted app is the usual suspect.
pub fn format_preset_app_id(id: &str, deleted: &[DeletedItem]) -> String {
    match deleted_stack_entry(deleted, id) {
        Some((_, name)) => crate::i18n::tf("app_state.deleted_app", &[("id", id), ("name", name)]),
        None => id.to_string(),
    }
}

/// Renders the missing start-set ids for the preset launch log,
/// through `format_preset_app_id` so both preset log sites render
/// a deleted app's id the same way.
pub fn format_missing_preset_ids(missing: &[String], deleted: &[DeletedItem]) -> String {
    missing
        .iter()
        .map(|id| format_preset_app_id(id, deleted))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Ids of the apps flagged "Start on launch", in list order.
pub fn start_on_launch_ids(destinations: &[DestinationEntry]) -> Vec<u64> {
    destinations
        .iter()
        .filter(|d| d.config.start_on_launch)
        .map(|d| d.id)
        .collect()
}

pub fn set_default_profile(profiles: &mut [VrchatProfile], target: Option<usize>) -> bool {
    let mut changed = false;
    for (i, profile) in profiles.iter_mut().enumerate() {
        let want = target == Some(i);
        if profile.is_default != want {
            profile.is_default = want;
            changed = true;
        }
    }
    changed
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
        let mut entries: Vec<DestinationEntry> = vec![DestinationEntry::from_config(
            2,
            DestinationConfig::default(),
        )];
        assert!(!move_destination_to_folder(&mut entries, &folders, 2, None));
        assert!(!move_destination_to_folder(
            &mut entries,
            &folders,
            99,
            Some("Streaming")
        ));
    }

    #[test]
    fn move_next_to_reorders_within_the_list() {
        let folders: Vec<String> = Vec::new();
        let mut entries: Vec<DestinationEntry> = (1..=4)
            .map(|id| DestinationEntry::from_config(id, DestinationConfig::default()))
            .collect();
        let ids = |entries: &[DestinationEntry]| entries.iter().map(|d| d.id).collect::<Vec<u64>>();

        // Drag 1 to just after 3: [2, 3, 1, 4].
        assert!(move_destination_next_to(
            &mut entries,
            &folders,
            1,
            3,
            false
        ));
        assert_eq!(ids(&entries), vec![2, 3, 1, 4]);

        // Drag 4 to just before 2: [4, 2, 3, 1].
        assert!(move_destination_next_to(&mut entries, &folders, 4, 2, true));
        assert_eq!(ids(&entries), vec![4, 2, 3, 1]);

        // Already in place (4 immediately before 2, same folder): no-op.
        assert!(!move_destination_next_to(
            &mut entries,
            &folders,
            4,
            2,
            true
        ));
        assert_eq!(ids(&entries), vec![4, 2, 3, 1]);

        // Same id and unknown ids are no-ops.
        assert!(!move_destination_next_to(
            &mut entries,
            &folders,
            2,
            2,
            true
        ));
        assert!(!move_destination_next_to(
            &mut entries,
            &folders,
            99,
            2,
            true
        ));
        assert!(!move_destination_next_to(
            &mut entries,
            &folders,
            2,
            99,
            false
        ));
        assert_eq!(ids(&entries), vec![4, 2, 3, 1]);
    }

    #[test]
    fn move_next_to_with_a_stale_folder_name_already_in_place_is_noop() {
        let folders = vec!["Known".to_string()];
        let mut ghost = DestinationConfig::default();
        ghost.folder = "Ghost".to_string();
        let mut entries = vec![
            DestinationEntry::from_config(1, ghost),
            DestinationEntry::from_config(2, DestinationConfig::default()),
        ];
        // 1 displays as ungrouped (its stored name is not a folder)
        // and already sits immediately before the ungrouped 2: the
        // drop changes nothing, and the stored name stays as it is.
        assert!(!move_destination_next_to(
            &mut entries,
            &folders,
            1,
            2,
            true
        ));
        assert_eq!(entries[0].config.folder, "Ghost");
        let ids: Vec<u64> = entries.iter().map(|e| e.id).collect();
        assert_eq!(ids, vec![1, 2]);

        // Out of place, the same drop still moves the entry and
        // normalizes the stored name to the displayed folder.
        assert!(move_destination_next_to(
            &mut entries,
            &folders,
            1,
            2,
            false
        ));
        assert_eq!(entries[1].config.folder, "");
        let ids: Vec<u64> = entries.iter().map(|e| e.id).collect();
        assert_eq!(ids, vec![2, 1]);
    }

    #[test]
    fn move_next_to_adopts_the_target_folder() {
        let folders = vec!["Streaming".to_string()];
        let mut cfg = DestinationConfig::default();
        cfg.folder = "Streaming".to_string();
        let mut entries = vec![
            DestinationEntry::from_config(1, DestinationConfig::default()),
            DestinationEntry::from_config(2, cfg),
            DestinationEntry::from_config(3, DestinationConfig::default()),
        ];

        // Drag ungrouped 3 to just before foldered 2: it joins the folder.
        assert!(move_destination_next_to(&mut entries, &folders, 3, 2, true));
        assert_eq!(entries[1].id, 3);
        assert_eq!(entries[1].config.folder, "Streaming");

        // Drag foldered 2 to just after ungrouped 1: it leaves the folder.
        assert!(move_destination_next_to(
            &mut entries,
            &folders,
            2,
            1,
            false
        ));
        assert_eq!(entries[1].id, 2);
        assert_eq!(entries[1].config.folder, "");
    }

    #[test]
    fn move_destination_swaps_with_neighbor() {
        let mut entries: Vec<DestinationEntry> = (1..=3)
            .map(|id| DestinationEntry::from_config(id, DestinationConfig::default()))
            .collect();
        let ids = |entries: &[DestinationEntry]| entries.iter().map(|e| e.id).collect::<Vec<u64>>();

        assert!(move_destination(&mut entries, 2, -1));
        assert_eq!(ids(&entries), vec![2, 1, 3]);

        assert!(move_destination(&mut entries, 2, 1));
        assert_eq!(ids(&entries), vec![1, 2, 3]);

        assert!(move_destination(&mut entries, 2, 1));
        assert_eq!(ids(&entries), vec![1, 3, 2]);
    }

    #[test]
    fn swap_destinations_swaps_non_adjacent_entries() {
        // The interleaved-folder case: the section neighbors of an
        // entry are not its flat-list neighbors.
        let mut entries: Vec<DestinationEntry> = (1..=3)
            .map(|id| DestinationEntry::from_config(id, DestinationConfig::default()))
            .collect();
        assert!(swap_destinations(&mut entries, 1, 3));
        let ids: Vec<u64> = entries.iter().map(|e| e.id).collect();
        assert_eq!(ids, vec![3, 2, 1]);
    }

    #[test]
    fn swap_destinations_unknown_or_same_id_is_noop() {
        let mut entries: Vec<DestinationEntry> = (1..=3)
            .map(|id| DestinationEntry::from_config(id, DestinationConfig::default()))
            .collect();
        assert!(!swap_destinations(&mut entries, 1, 99));
        assert!(!swap_destinations(&mut entries, 99, 1));
        assert!(!swap_destinations(&mut entries, 2, 2));
        let ids: Vec<u64> = entries.iter().map(|e| e.id).collect();
        assert_eq!(ids, vec![1, 2, 3]);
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
        let mut entries: Vec<DestinationEntry> = vec![DestinationEntry::from_config(
            1,
            DestinationConfig::default(),
        )];
        restore_deleted(&mut entries, DestinationConfig::default(), 7, 42);
        let ids: Vec<u64> = entries.iter().map(|e| e.id).collect();
        assert_eq!(ids, vec![1, 42]);
    }

    #[test]
    fn deleted_stack_pops_in_lifo_order() {
        let mut stack: Vec<DeletedItem> = Vec::new();
        for n in 1..=3 {
            let mut cfg = DestinationConfig::default();
            cfg.id = format!("app-{n}");
            assert!(push_deleted(&mut stack, DeletedItem::App(cfg, n)).is_none());
        }
        let popped: Vec<String> = std::iter::from_fn(|| stack.pop())
            .map(|item| match item {
                DeletedItem::App(cfg, _) => cfg.id,
                _ => panic!("only apps were pushed"),
            })
            .collect();
        assert_eq!(popped, vec!["app-3", "app-2", "app-1"]);
    }

    #[test]
    fn deleted_stack_lookup_ignores_presets_and_folders() {
        let mut stack: Vec<DeletedItem> = Vec::new();
        let mut profile = VrchatProfile::default();
        profile.name = "Preset".to_string();
        assert!(push_deleted(&mut stack, DeletedItem::Preset(profile, 0)).is_none());
        assert!(push_deleted(
            &mut stack,
            DeletedItem::Folder("Folder".to_string(), 0, vec!["app-1".to_string()])
        )
        .is_none());
        // Neither a preset nor a folder entry names a deleted app,
        // not even through the folder's recorded member ids.
        assert!(deleted_stack_entry(&stack, "app-1").is_none());
        let mut cfg = DestinationConfig::default();
        cfg.id = "app-1".to_string();
        cfg.name = "App".to_string();
        assert!(push_deleted(&mut stack, DeletedItem::App(cfg, 0)).is_none());
        assert_eq!(deleted_stack_entry(&stack, "app-1"), Some(("app-1", "App")));
    }

    #[test]
    fn deleted_stack_evicts_oldest_past_cap_and_prunes_its_profile_refs() {
        let mut stack: Vec<DeletedItem> = Vec::new();
        let mut evicted = None;
        for n in 1..=(DELETED_STACK_CAP + 1) {
            let mut cfg = DestinationConfig::default();
            cfg.id = format!("app-{n}");
            if let Some(old) = push_deleted(&mut stack, DeletedItem::App(cfg, 0)) {
                evicted = Some(old);
            }
        }
        assert_eq!(stack.len(), DELETED_STACK_CAP);
        // The first delete fell off; the rest are still restorable.
        let DeletedItem::App(evicted_cfg, _) = evicted.expect("one entry evicted past the cap")
        else {
            panic!("only apps were pushed");
        };
        assert_eq!(evicted_cfg.id, "app-1");
        assert!(deleted_stack_entry(&stack, "app-1").is_none());
        assert_eq!(deleted_stack_entry(&stack, "app-2"), Some(("app-2", "App")));
        // Eviction is the moment the evicted app's profile references
        // end; ids still on the stack keep theirs.
        let mut profiles = vec![VrchatProfile {
            name: "One".to_string(),
            app_ids: vec!["app-1".to_string(), "app-2".to_string()],
            ..Default::default()
        }];
        assert_eq!(prune_profile_app_id(&mut profiles, &evicted_cfg.id), 1);
        assert_eq!(profiles[0].app_ids, vec!["app-2".to_string()]);
    }

    #[test]
    fn index_after_removal_shifts_only_later_indexes() {
        assert_eq!(index_after_removal(None, 1), None);
        assert_eq!(index_after_removal(Some(0), 1), Some(0));
        assert_eq!(index_after_removal(Some(1), 1), None);
        assert_eq!(index_after_removal(Some(2), 1), Some(1));
        assert_eq!(index_after_removal(Some(3), 0), Some(2));
    }

    #[test]
    fn prune_profile_app_id_removes_from_all_profiles() {
        let mut profiles = vec![
            VrchatProfile {
                name: "One".to_string(),
                app_ids: vec!["app-1".to_string(), "app-2".to_string()],
                ..Default::default()
            },
            VrchatProfile {
                name: "Two".to_string(),
                app_ids: vec!["app-2".to_string()],
                ..Default::default()
            },
            VrchatProfile {
                name: "Three".to_string(),
                ..Default::default()
            },
        ];
        assert_eq!(prune_profile_app_id(&mut profiles, "app-2"), 2);
        assert_eq!(profiles[0].app_ids, vec!["app-1".to_string()]);
        assert!(profiles[1].app_ids.is_empty());
        // An id no profile references removes nothing.
        assert_eq!(prune_profile_app_id(&mut profiles, "app-9"), 0);
    }

    #[test]
    fn toggle_profile_app_id_toggles_each_id_independently() {
        let mut app_ids: Vec<String> = Vec::new();
        // Selecting one app adds only its id; the membership test
        // the editor runs for another app stays false.
        assert!(toggle_profile_app_id(&mut app_ids, "app-1", true));
        assert_eq!(app_ids, vec!["app-1".to_string()]);
        assert!(!app_ids.iter().any(|id| id == "app-2"));
        // Re-selecting the same app changes nothing (no duplicate).
        assert!(!toggle_profile_app_id(&mut app_ids, "app-1", true));
        assert_eq!(app_ids.len(), 1);
        // A second app toggles on its own id.
        assert!(toggle_profile_app_id(&mut app_ids, "app-2", true));
        assert_eq!(app_ids.len(), 2);
        // Deselecting one leaves the other in place.
        assert!(toggle_profile_app_id(&mut app_ids, "app-1", false));
        assert_eq!(app_ids, vec!["app-2".to_string()]);
        // Deselecting an absent app changes nothing.
        assert!(!toggle_profile_app_id(&mut app_ids, "app-1", false));
    }

    #[test]
    fn missing_preset_app_ids_reports_only_gone_ids_in_order() {
        let existing: Vec<&str> = vec!["app-1", "app-3"];
        let app_ids = vec![
            "app-1".to_string(),
            "app-2".to_string(),
            "app-3".to_string(),
            "app-9".to_string(),
        ];
        assert_eq!(
            missing_preset_app_ids(&app_ids, &existing),
            vec!["app-2".to_string(), "app-9".to_string()]
        );
        // Nothing missing, and an empty start set, both report none.
        let present = vec!["app-1".to_string(), "app-3".to_string()];
        assert!(missing_preset_app_ids(&present, &existing).is_empty());
        assert!(missing_preset_app_ids(&[], &existing).is_empty());
    }

    #[test]
    fn display_advertised_ip_prefers_a_parseable_override() {
        let cached: std::net::Ipv4Addr = "192.168.1.10".parse().unwrap();
        // A valid override wins even before the cache is refreshed,
        // and surrounding whitespace is fine.
        assert_eq!(
            display_advertised_ip("192.168.1.50", cached).to_string(),
            "192.168.1.50"
        );
        assert_eq!(
            display_advertised_ip("  192.168.1.50 ", cached).to_string(),
            "192.168.1.50"
        );
        // Empty and unparseable text fall back to the cache.
        assert_eq!(display_advertised_ip("", cached), cached);
        assert_eq!(display_advertised_ip("not-an-ip", cached), cached);
    }

    fn deleted_entry(id: &str, name: &str) -> DeletedItem {
        let mut cfg = DestinationConfig::default();
        cfg.id = id.to_string();
        cfg.name = name.to_string();
        DeletedItem::App(cfg, 0)
    }

    #[test]
    fn format_missing_preset_ids_names_the_just_deleted_app() {
        let missing = vec!["app-2".to_string(), "app-9".to_string()];
        // Empty stack: plain ids.
        assert_eq!(format_missing_preset_ids(&missing, &[]), "app-2, app-9");
        // A stack entry for another app changes nothing.
        assert_eq!(
            format_missing_preset_ids(&missing, &[deleted_entry("app-5", "Other")]),
            "app-2, app-9"
        );
        // A stacked app's own id gains its name as a hint. The
        // expected text is in the default locale (English): the
        // tests never init a language, so i18n resolves to the
        // fallback.
        assert_eq!(
            format_missing_preset_ids(&missing, &[deleted_entry("app-2", "Foo")]),
            "app-2 (deleted app \"Foo\"), app-9"
        );
    }

    #[test]
    fn format_preset_app_id_names_the_just_deleted_app() {
        assert_eq!(format_preset_app_id("app-2", &[]), "app-2");
        assert_eq!(
            format_preset_app_id("app-2", &[deleted_entry("app-5", "Other")]),
            "app-2"
        );
        assert_eq!(
            format_preset_app_id("app-2", &[deleted_entry("app-2", "Foo")]),
            "app-2 (deleted app \"Foo\")"
        );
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
    #[test]
    fn set_default_profile_makes_the_target_the_only_default() {
        let mut profiles = vec![
            VrchatProfile {
                name: "One".to_string(),
                is_default: true,
                ..Default::default()
            },
            VrchatProfile {
                name: "Two".to_string(),
                ..Default::default()
            },
            VrchatProfile {
                name: "Three".to_string(),
                ..Default::default()
            },
        ];
        // Moving the default clears the previous holder.
        assert!(set_default_profile(&mut profiles, Some(2)));
        assert_eq!(
            profiles.iter().map(|p| p.is_default).collect::<Vec<_>>(),
            vec![false, false, true]
        );
        // Setting the same target again changes nothing.
        assert!(!set_default_profile(&mut profiles, Some(2)));
    }
    #[test]
    fn set_default_profile_with_no_target_clears_the_default() {
        let mut profiles = vec![
            VrchatProfile {
                name: "One".to_string(),
                ..Default::default()
            },
            VrchatProfile {
                name: "Two".to_string(),
                is_default: true,
                ..Default::default()
            },
        ];
        // Clearing leaves no default at all, which the panel and
        // the launch paths already treat as a valid state.
        assert!(set_default_profile(&mut profiles, None));
        assert!(profiles.iter().all(|p| !p.is_default));
        // Clearing when nothing is default changes nothing.
        assert!(!set_default_profile(&mut profiles, None));
    }
}
