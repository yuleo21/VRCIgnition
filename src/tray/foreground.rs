//! Foreground hand-off eligibility: which windows count as one
//! the user was working in, and the short history of them the
//! hand-off picks its target from.

/// The facts the history's admission test judges, gathered from
/// one foreground window (already normalized to its root owner
/// window) by the thin Win32 layer. Kept as plain data so the
/// decision itself is a pure function with a test table.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)] // Gathered on Windows; tests cover it everywhere.
pub(crate) struct ForegroundFacts {
    /// The window's owning process is this process. Any window
    /// of ours — main, tray, or a helper — is never a hand-off
    /// target, whatever its other facts say.
    pub pid_is_ours: bool,
    /// The window class name, exactly as GetClassNameW reports it.
    pub class_name: String,
    /// IsWindowVisible.
    pub visible: bool,
    /// DWMWA_CLOAKED is nonzero (another virtual desktop, or
    /// suspended by the shell): the window is not really here.
    pub cloaked: bool,
    /// GetWindow(GW_OWNER) is non-null: a dialog or popup owned
    /// by another window, not the window itself.
    pub has_owner: bool,
    /// The extended window style (GWL_EXSTYLE), judged for the
    /// tool-window bits by the pure function.
    pub ex_style: u32,
}

/// WS_EX_TOOLWINDOW: a floating tool palette, not a task window.
#[allow(dead_code)] // Read by judge_foreground; tests cover it everywhere.
pub(crate) const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;

/// WS_EX_APPWINDOW: the window forces itself onto the taskbar —
/// a tool window carrying it is a real task window after all.
#[allow(dead_code)] // Read by judge_foreground; tests cover it everywhere.
pub(crate) const WS_EX_APPWINDOW: u32 = 0x0004_0000;

/// Why a foreground window was not admitted to the history (or,
/// at hand-off time, no longer counts).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // Produced on Windows; tests cover it everywhere.
pub(crate) enum ForegroundReject {
    OurProcess,
    DenylistedClass,
    NotVisible,
    Cloaked,
    HasOwner,
    ToolwindowWithoutAppWindow,
}

/// Shell and system window classes that are never a window the
/// user was working in, kept as insurance behind the structural
/// checks: clicking the tray icon momentarily foregrounds the
/// taskbar or the notification overflow, and the Alt-Tab switcher
/// itself flashes through the foreground; without the list the
/// hand-off could land on the taskbar. Exact matches only.
#[allow(dead_code)] // Read by judge_foreground; tests cover it everywhere.
pub(crate) const FOREGROUND_CLASS_DENYLIST: &[&str] = &[
    "Shell_TrayWnd",
    "Shell_SecondaryTrayWnd",
    "NotifyIconOverflowWindow",
    "Progman",
    "WorkerW",
    "MultitaskingViewFrame",
    "XamlExplorerHostIslandWindow",
    "ForegroundStaging",
    "Windows.UI.Core.CoreWindow",
    "IME",
    "MSCTFIME UI",
];

/// The history's admission test: the Alt-Tab eligibility
/// criteria, so the history holds only windows the user could
/// have been working in. The checks run in the reviewers' order:
/// our own process first, then the class denylist (it names the
/// failure the log otherwise cannot explain), then visible, not
/// cloaked, no owner, and not a bare tool window. An empty title
/// is deliberately NOT a rejection (a window between titles is
/// still a work window), and neither is an owner by itself in
/// the gathering — the gathering normalizes to the root owner
/// window first, so an owned dialog arrives here as its owner.
#[allow(dead_code)] // Used by the Windows hook callback; tests cover it everywhere.
pub(crate) fn judge_foreground(facts: &ForegroundFacts) -> Result<(), ForegroundReject> {
    if facts.pid_is_ours {
        return Err(ForegroundReject::OurProcess);
    }
    if FOREGROUND_CLASS_DENYLIST.contains(&facts.class_name.as_str()) {
        return Err(ForegroundReject::DenylistedClass);
    }
    if !facts.visible {
        return Err(ForegroundReject::NotVisible);
    }
    if facts.cloaked {
        return Err(ForegroundReject::Cloaked);
    }
    if facts.has_owner {
        return Err(ForegroundReject::HasOwner);
    }
    if facts.ex_style & WS_EX_TOOLWINDOW != 0 && facts.ex_style & WS_EX_APPWINDOW == 0 {
        return Err(ForegroundReject::ToolwindowWithoutAppWindow);
    }
    Ok(())
}

/// How many recent foreign foreground windows the history
/// keeps. A hand-off only ever needs the newest live one; the
/// few behind it are the fallback for entries that closed in the
/// meantime.
#[allow(dead_code)] // Written by the Windows hook callback; tests cover it everywhere.
pub(crate) const FOREGROUND_HISTORY_CAP: usize = 4;

/// A short history of recent foreign foreground windows, newest
/// first. Written only by the tray thread's EVENT_SYSTEM_FOREGROUND
/// hook callback (through the channel's mutex), so the order is
/// the order the OS reported the switches in — never the order a
/// frame happened to observe them.
#[derive(Debug, Default)]
#[allow(dead_code)] // Written by the Windows hook callback; tests cover it everywhere.
pub struct ForegroundHistory {
    entries: Vec<usize>,
}

#[allow(dead_code)] // Written by the Windows hook callback; tests cover it everywhere.
impl ForegroundHistory {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    /// Records a foreground window as the most recent one. A
    /// window already in the history moves to the front instead
    /// of appearing twice; the oldest entries fall off the cap.
    /// Null is never a window and is never recorded (the hook
    /// callback admits only what judge_foreground accepts, so
    /// this is a second line of defense).
    pub fn record(&mut self, hwnd: usize) {
        if hwnd == 0 {
            return;
        }
        self.entries.retain(|&entry| entry != hwnd);
        self.entries.insert(0, hwnd);
        self.entries.truncate(FOREGROUND_HISTORY_CAP);
    }

    /// The remembered windows, newest first.
    pub fn entries(&self) -> &[usize] {
        &self.entries
    }

    /// A copy of the history, for the pending hand-off snapshot:
    /// the hand-off must work from the history as it stood at the
    /// hide decision, because the hide itself fires a foreground
    /// event (to whatever window the OS picks) that would
    /// otherwise become the newest entry and name the wrong
    /// target.
    pub fn snapshot(&self) -> Vec<usize> {
        self.entries.clone()
    }
}

/// The hand-off's candidate windows, in the order they are
/// tried: the pinned target first (the window the user came
/// from when the main window last became the foreground), then
/// the history, newest first. Duplicates (the pin is usually
/// also the history's head) and null appear once / not at all.
#[allow(dead_code)] // Used by the Windows hand-off; tests cover it everywhere.
pub(crate) fn handoff_candidates(pinned: Option<usize>, history: &[usize]) -> Vec<usize> {
    let mut candidates: Vec<usize> = Vec::new();
    if let Some(pin) = pinned {
        if pin != 0 {
            candidates.push(pin);
        }
    }
    for &hwnd in history {
        if hwnd != 0 && !candidates.contains(&hwnd) {
            candidates.push(hwnd);
        }
    }
    candidates
}

/// Chooses among a hand-off's live, eligible candidates, given
/// in preference order as (window, is-minimized) pairs: the
/// first non-minimized one, else the first minimized one, else
/// none. SetForegroundWindow does not restore a minimized
/// window, so handing the foreground to one leaves it on a
/// window the user cannot see (and the guard then reports the
/// landing as held); a minimized candidate is therefore only
/// ever the fallback when nothing visible is on offer. The
/// chosen window's show state is never changed here — restoring
/// a window the user minimized is not this app's call.
#[allow(dead_code)] // Used by the Windows hand-offs; tests cover it everywhere.
pub(crate) fn preferred_handoff_candidate(candidates: &[(usize, bool)]) -> Option<usize> {
    candidates
        .iter()
        .find(|&&(_, iconic)| !iconic)
        .or_else(|| candidates.first())
        .map(|&(hwnd, _)| hwnd)
}

#[cfg(test)]
mod tests {
    use super::{
        handoff_candidates, judge_foreground, preferred_handoff_candidate, ForegroundFacts,
        ForegroundHistory, ForegroundReject, FOREGROUND_CLASS_DENYLIST, FOREGROUND_HISTORY_CAP,
        WS_EX_APPWINDOW, WS_EX_TOOLWINDOW,
    };

    #[test]
    fn handoff_candidate_prefers_a_non_minimized_window() {
        // (window, is-minimized) pairs in preference order.
        // The first entry wins when it is not minimized.
        assert_eq!(
            preferred_handoff_candidate(&[(0x100, false), (0x200, false)]),
            Some(0x100)
        );
        // A minimized head is passed over for the next visible
        // window: SetForegroundWindow would not restore it.
        assert_eq!(
            preferred_handoff_candidate(&[(0x100, true), (0x200, false)]),
            Some(0x200)
        );
        // With only minimized candidates, the first is the
        // fallback — a hand-off to it beats none at all.
        assert_eq!(
            preferred_handoff_candidate(&[(0x100, true), (0x200, true)]),
            Some(0x100)
        );
        assert_eq!(preferred_handoff_candidate(&[]), None);
    }
    #[test]
    fn foreground_history_is_newest_first_deduped_and_capped() {
        // The hook's records, in the order the OS reported the
        // switches: newest first, a repeat moves to the front
        // instead of duplicating, and the cap drops the oldest.
        let mut history = ForegroundHistory::new();
        assert!(history.entries().is_empty());
        history.record(0x100);
        history.record(0x200);
        history.record(0x300);
        assert_eq!(history.entries(), &[0x300, 0x200, 0x100]);
        history.record(0x100);
        assert_eq!(history.entries(), &[0x100, 0x300, 0x200]);
        history.record(0x400);
        history.record(0x500);
        assert_eq!(history.entries().len(), FOREGROUND_HISTORY_CAP);
        assert_eq!(history.entries(), &[0x500, 0x400, 0x100, 0x300]);
        // Null is never a window and is never recorded.
        history.record(0);
        assert_eq!(history.entries(), &[0x500, 0x400, 0x100, 0x300]);
        // A snapshot is a copy of the same order.
        assert_eq!(history.snapshot(), history.entries().to_vec());
    }
    /// A plain work window's facts: the baseline the eligibility
    /// table mutates one fact at a time.
    fn work_window_facts() -> ForegroundFacts {
        ForegroundFacts {
            pid_is_ours: false,
            class_name: "CabinetWClass".to_string(),
            visible: true,
            cloaked: false,
            has_owner: false,
            ex_style: 0,
        }
    }
    #[test]
    fn judge_foreground_accepts_a_normal_work_window() {
        assert_eq!(judge_foreground(&work_window_facts()), Ok(()));
        // An empty title is not a rejection: a window between
        // titles is still a work window.
        let mut facts = work_window_facts();
        facts.class_name = "SomeAppMainWindow".to_string();
        assert_eq!(judge_foreground(&facts), Ok(()));
    }
    #[test]
    fn judge_foreground_rejects_our_own_process_first() {
        // Any window of this process — main, tray, or a helper —
        // is never a target, whatever else is true of it.
        let mut facts = work_window_facts();
        facts.pid_is_ours = true;
        assert_eq!(judge_foreground(&facts), Err(ForegroundReject::OurProcess));
        // The process check outranks the rest of the table.
        facts.visible = false;
        facts.cloaked = true;
        assert_eq!(judge_foreground(&facts), Err(ForegroundReject::OurProcess));
    }
    #[test]
    fn judge_foreground_rejects_every_denylisted_shell_class() {
        // The case-2 pollution: the taskbar, the notification
        // overflow and the Alt-Tab switcher itself flash through
        // the foreground around a tray click and must never be
        // recorded as the window the user was working in.
        for class in FOREGROUND_CLASS_DENYLIST {
            let mut facts = work_window_facts();
            facts.class_name = class.to_string();
            assert_eq!(
                judge_foreground(&facts),
                Err(ForegroundReject::DenylistedClass),
                "class {class} must be rejected"
            );
        }
        // The denylist is exact-match: a class that merely
        // contains a listed name is a different window.
        let mut facts = work_window_facts();
        facts.class_name = "MyShell_TrayWndClone".to_string();
        assert_eq!(judge_foreground(&facts), Ok(()));
    }
    #[test]
    fn judge_foreground_rejects_invisible_cloaked_and_owned_windows() {
        let mut facts = work_window_facts();
        facts.visible = false;
        assert_eq!(judge_foreground(&facts), Err(ForegroundReject::NotVisible));

        let mut facts = work_window_facts();
        facts.cloaked = true;
        assert_eq!(judge_foreground(&facts), Err(ForegroundReject::Cloaked));

        let mut facts = work_window_facts();
        facts.has_owner = true;
        assert_eq!(judge_foreground(&facts), Err(ForegroundReject::HasOwner));
    }
    #[test]
    fn judge_foreground_toolwindow_needs_the_appwindow_bit() {
        // A bare tool window (floating palette) is not a task
        // window; a tool window that also forces itself onto the
        // taskbar is one.
        let mut facts = work_window_facts();
        facts.ex_style = WS_EX_TOOLWINDOW;
        assert_eq!(
            judge_foreground(&facts),
            Err(ForegroundReject::ToolwindowWithoutAppWindow)
        );

        let mut facts = work_window_facts();
        facts.ex_style = WS_EX_TOOLWINDOW | WS_EX_APPWINDOW;
        assert_eq!(judge_foreground(&facts), Ok(()));

        let mut facts = work_window_facts();
        facts.ex_style = WS_EX_APPWINDOW;
        assert_eq!(judge_foreground(&facts), Ok(()));
    }
    #[test]
    fn handoff_candidates_put_the_pin_first_and_dedupe() {
        // The pin is the window the user came from; the history
        // behind it is the fallback. The pin usually IS the
        // history's head and must not appear twice.
        assert_eq!(
            handoff_candidates(Some(0x100), &[0x100, 0x200, 0x300]),
            vec![0x100, 0x200, 0x300]
        );
        assert_eq!(
            handoff_candidates(Some(0x50), &[0x100, 0x200]),
            vec![0x50, 0x100, 0x200]
        );
        assert_eq!(
            handoff_candidates(None, &[0x100, 0x200]),
            vec![0x100, 0x200]
        );
        // No pin and no history: no candidates. Null is never a
        // candidate, from either source.
        assert!(handoff_candidates(None, &[]).is_empty());
        assert_eq!(handoff_candidates(Some(0), &[0, 0x100]), vec![0x100]);
    }
}
