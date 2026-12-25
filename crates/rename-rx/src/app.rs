use std::collections::{BTreeSet, HashMap, HashSet};
use std::ops::RangeInclusive;
use std::path::PathBuf;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant, SystemTime};

use chrono::{DateTime, Local};
use eframe::egui::{
    self, Align, Align2, Button, Color32, ComboBox, CornerRadius, CursorIcon, FontFamily, FontId,
    Frame, Key, LayerId, Layout, Margin, Modifiers, Order, Rect, ResizeDirection, RichText, Sense,
    Shadow, Stroke, StrokeKind, TextEdit, Theme, Ui, ViewportCommand, pos2, vec2,
};
use egui_extras::{Column, TableBuilder, TableRow};
use rename_rx_core::{
    CaseMode, CaseRule, CharacterOrigin, ExtensionRule, FileEntry, FileId, InsertAnchor,
    InsertRule, KeepRule, MoveAnchor, MoveRule, NewNameRule, RegexRule, RemoveRule, RenameOutcome,
    RenameStep, ReplaceRule, Rule, RuleKind, RuleSet, SerializePosition, SerializeRule, Severity,
    SortMethod, SortRule, TextRule, ValidationReport, build_preview, execute as execute_rename,
    plan_steps,
};

use crate::instance::InstanceServer;
use crate::settings::{self, Settings, ThemePreference, UiScale, WindowControlsStyle};
use crate::theme::{self, Palette, semibold};
use crate::tools::{Tool, ToolState, show_tools_used_by};

const ROW_HEIGHT: f32 = 30.0;
const TABLE_HEADER_HEIGHT: f32 = 30.0;
const INDEX_COLUMN_DEFAULT_WIDTH: f32 = 42.0;
const INDEX_COLUMN_MIN_WIDTH: f32 = 36.0;
const INDEX_COLUMN_MAX_WIDTH: f32 = 64.0;
const ORIGINAL_COLUMN_DEFAULT_WIDTH: f32 = 280.0;
const ORIGINAL_COLUMN_MIN_WIDTH: f32 = 150.0;
const TYPE_COLUMN_DEFAULT_WIDTH: f32 = 78.0;
const TYPE_COLUMN_MIN_WIDTH: f32 = 60.0;
const TYPE_COLUMN_MAX_WIDTH: f32 = 120.0;
const PREVIEW_MIN_WIDTH: f32 = 160.0;
const CREATED_COLUMN_DEFAULT_WIDTH: f32 = 104.0;
const CREATED_COLUMN_MIN_WIDTH: f32 = 90.0;
const CREATED_COLUMN_MAX_WIDTH: f32 = 140.0;
const COLUMN_RESIZE_GRAB_WIDTH: f32 = 8.0;
const HEADER_FONT_SIZE: f32 = 12.5;
const RULE_ROW_HEIGHT: f32 = 34.0;
const RULE_ACTION_SIZE: f32 = 24.0;
const RULE_ACTIONS_WIDTH: f32 = RULE_ACTION_SIZE;
const BEFORE_AFTER_WIDTH: f32 = 96.0;
const SPINBOX_WIDTH: f32 = 72.0;
/// Delay before a held spin arrow starts repeating, in seconds.
const SPIN_HOLD_DELAY_SECS: f64 = 0.4;
/// Interval between repeated steps while a spin arrow is held, in seconds.
const SPIN_HOLD_INTERVAL_SECS: f64 = 0.08;
/// How long to wait for the compositor to answer an activation-token request.
const WINDOW_TOKEN_TIMEOUT: Duration = Duration::from_millis(300);

#[derive(Clone, Copy)]
struct RuleColumns {
    name: f32,
    controls: f32,
    settings: f32,
    actions: f32,
    gap: f32,
}

#[derive(Default)]
struct PreviewCache {
    order: Vec<usize>,
    previews: Vec<String>,
    report: ValidationReport,
    dirty: bool,
}

struct FileTableContext<'a> {
    files: &'a [FileEntry],
    selected: &'a BTreeSet<FileId>,
    order: &'a [usize],
    previews: &'a [String],
    palette: &'a Palette,
}

struct Notice {
    text: String,
    error: bool,
}

struct FileManagerRow<'a> {
    name: &'a str,
    current: Option<bool>,
    available: bool,
    install: fn() -> Notice,
    remove: fn() -> Notice,
}

impl PreviewCache {
    fn new() -> Self {
        Self {
            dirty: true,
            ..Self::default()
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RuleSettings {
    Replace,
    Regex,
    Serialize,
}

#[derive(Clone, Copy)]
enum WindowControlIcon {
    Close,
    Minimize,
    Maximize(bool),
}

#[derive(Clone, Copy)]
enum SpinDirection {
    Up,
    Down,
}

#[derive(Clone, Copy, Debug)]
struct SpinPress {
    down_on_arrow: bool,
    was_held: bool,
    primary_down: bool,
}

impl SpinPress {
    fn holds_arrow(self) -> bool {
        // egui clears its click state after `max_click_duration` (0.8 s), but
        // the pointer can still be down on the arrow we started holding.
        self.primary_down && (self.down_on_arrow || self.was_held)
    }
}

#[derive(Clone, Copy, Debug)]
struct SpinHold {
    repeat_at: f64,
    last_step_at: Option<f64>,
}

impl SpinHold {
    fn new(now: f64) -> Self {
        Self {
            repeat_at: now + SPIN_HOLD_DELAY_SECS,
            last_step_at: None,
        }
    }

    fn next_step_at(&self) -> Option<f64> {
        match self.last_step_at {
            None => None,
            Some(last_step_at) if last_step_at < self.repeat_at => Some(self.repeat_at),
            Some(last_step_at) => Some(last_step_at + SPIN_HOLD_INTERVAL_SECS),
        }
    }

    fn step_due(&self, now: f64) -> bool {
        self.next_step_at().is_none_or(|deadline| now >= deadline)
    }

    fn record_step(&mut self, now: f64) {
        self.last_step_at = Some(now);
    }

    fn next_repaint_in(&self, now: f64) -> Duration {
        self.next_step_at().map_or(Duration::ZERO, |deadline| {
            Duration::from_secs_f64((deadline - now).max(0.0))
        })
    }
}

#[derive(Clone, Copy)]
enum ToolColumn {
    Visible,
    Hidden,
}

#[derive(Clone, Copy)]
enum PresetRowState {
    Selected,
    Unselected,
}

impl From<bool> for PresetRowState {
    fn from(selected: bool) -> Self {
        if selected {
            Self::Selected
        } else {
            Self::Unselected
        }
    }
}

impl RuleSettings {
    fn title(self) -> &'static str {
        match self {
            Self::Replace => "Replace Options",
            Self::Regex => "Regular Expression Options",
            Self::Serialize => "Serialize Options",
        }
    }

    fn tooltip(self) -> &'static str {
        match self {
            Self::Replace => "Replace options",
            Self::Regex => "Regular expression options",
            Self::Serialize => "Serialize options",
        }
    }
}

/// The rule instance whose settings modal is open.
#[derive(Clone, Copy)]
struct RuleSettingsTarget {
    index: usize,
    kind: RuleSettings,
}

#[derive(Clone, Copy)]
enum RuleActionIcon {
    Add,
    Remove,
}

#[derive(Clone, Copy)]
struct RuleRowMeta {
    index: usize,
    action: Option<RuleActionIcon>,
}

#[derive(Clone, Copy)]
struct RuleRowRequest {
    index: usize,
    action: RuleActionIcon,
}

#[derive(Default)]
struct RuleRowActions {
    request: Option<RuleRowRequest>,
}

fn rule_has_settings(rule: &Rule, kind: RuleSettings) -> bool {
    matches!(
        (kind, rule),
        (RuleSettings::Replace, Rule::Replace(_))
            | (RuleSettings::Regex, Rule::Regex(_))
            | (RuleSettings::Serialize, Rule::Serialize(_))
    )
}

/// Modal dialogs that can be open at the same time.
#[derive(Default)]
struct ModalState {
    settings: bool,
    about: bool,
    validation: bool,
}

/// Presets dialog and its inline name editor.
#[derive(Default)]
struct PresetUiState {
    open: bool,
    name_open: bool,
    name_focus: bool,
}

/// Work requested by a button or shortcut and handled at the end of the frame.
#[derive(Default)]
struct Requests {
    add_files: bool,
    rename: bool,
}

/// Result of the last successful rename, shown in a modal.
#[derive(Debug)]
struct RenameSummary {
    renamed: usize,
    /// Entries that were renamed on disk but could not be read back.
    failures: usize,
}

impl RenameSummary {
    /// Footer text describing the same outcome.
    fn status_line(&self) -> String {
        if self.failures == 0 {
            format!(
                "{} {} renamed",
                self.renamed,
                plural(self.renamed, "file", "files")
            )
        } else {
            format!(
                "{} renamed; {} could not be reloaded",
                self.renamed, self.failures
            )
        }
    }

    /// Main line of the success modal.
    fn headline(&self) -> String {
        format!(
            "{} {} renamed successfully.",
            self.renamed,
            plural(self.renamed, "file was", "files were")
        )
    }

    /// Warning line for entries that were renamed but could not be read back.
    fn reload_warning(&self) -> Option<String> {
        (self.failures > 0).then(|| {
            format!(
                "{} {}",
                self.failures,
                plural(
                    self.failures,
                    "file could not be reloaded and was removed from the list.",
                    "files could not be reloaded and were removed from the list.",
                )
            )
        })
    }
}

/// A spawned window waiting for a compositor activation token.
struct PendingWindow {
    paths: Vec<PathBuf>,
    requested_at: Instant,
}

pub(crate) struct RenameRxApp {
    settings: Settings,
    window_surface: WindowSurface,
    theme: Theme,
    system_dark: Option<bool>,
    watcher: Option<dark_light::Watcher>,
    last_theme_check: Instant,

    rules: RuleSet,
    files: Vec<FileEntry>,
    next_file_id: u64,
    selected: BTreeSet<u64>,
    selection_anchor: Option<usize>,
    preview: PreviewCache,
    created_column_width: f32,
    last_file_table_width: f32,
    status: String,
    requests: Requests,
    last_rename: Option<Vec<RenameOutcome>>,
    confirm_rename_open: bool,
    rename_error: Option<String>,
    rename_summary: Option<RenameSummary>,

    modals: ModalState,
    rule_settings: Option<RuleSettingsTarget>,
    presets: crate::presets::PresetStore,
    preset_ui: PresetUiState,
    preset_selected: Option<String>,
    preset_name: String,
    preset_error: Option<String>,
    preset_notice: Option<String>,
    preset_delete: Option<String>,
    tools_open: bool,
    desktop_notice: Option<Notice>,
    file_manager_notice: Option<Notice>,
    /// Keeps the instance socket bound for as long as the window is open.
    instance: Option<InstanceServer>,
    incoming: Option<Receiver<Vec<PathBuf>>>,
    incoming_files: Vec<PathBuf>,
    incoming_error: Option<String>,
    pending_window: Option<PendingWindow>,
}

impl RenameRxApp {
    pub(crate) fn new(
        cc: &eframe::CreationContext<'_>,
        initial_paths: Vec<PathBuf>,
        server: Option<InstanceServer>,
        window_surface: WindowSurface,
    ) -> Self {
        theme::install(&cc.egui_ctx);

        let settings = Settings::load();
        cc.egui_ctx.set_zoom_factor(settings.ui_scale.factor());
        let system_dark = settings::detect_system_dark();
        let theme = settings.theme.resolve(system_dark);
        theme::set(&cc.egui_ctx, theme);

        let watcher = if settings.theme == ThemePreference::System {
            settings::watch_system_theme()
        } else {
            None
        };

        let mut app = Self {
            settings,
            window_surface,
            theme,
            system_dark,
            watcher,
            last_theme_check: Instant::now(),
            rules: RuleSet::default(),
            files: Vec::new(),
            next_file_id: 0,
            selected: BTreeSet::new(),
            selection_anchor: None,
            preview: PreviewCache::new(),
            created_column_width: CREATED_COLUMN_DEFAULT_WIDTH,
            last_file_table_width: 0.0,
            status: "Ready".to_owned(),
            requests: Requests::default(),
            last_rename: None,
            confirm_rename_open: false,
            rename_error: None,
            rename_summary: None,
            modals: ModalState::default(),
            rule_settings: None,
            presets: crate::presets::PresetStore::load(),
            preset_ui: PresetUiState::default(),
            preset_selected: None,
            preset_name: String::new(),
            preset_error: None,
            preset_notice: None,
            preset_delete: None,
            tools_open: false,
            desktop_notice: None,
            file_manager_notice: None,
            instance: None,
            incoming: None,
            incoming_files: Vec::new(),
            incoming_error: None,
            pending_window: None,
        };

        app.add_paths(initial_paths);

        if let Some(server) = server {
            let ctx = cc.egui_ctx.clone();
            match server.start(move || ctx.request_repaint()) {
                Ok(receiver) => {
                    app.instance = Some(server);
                    app.incoming = Some(receiver);
                }
                Err(error) => {
                    log::warn!("could not listen for other Rename RX launches: {error}");
                }
            }
        }

        app
    }

    fn palette(&self) -> Palette {
        Palette::for_theme(self.theme)
    }

    // ---------------------------------------------------------------- theme

    /// Persists native egui zoom changes, such as the keyboard shortcuts.
    fn sync_ui_scale(&mut self, ctx: &egui::Context) {
        let actual = UiScale::from_zoom_factor(ctx.zoom_factor());
        if actual == self.settings.ui_scale {
            return;
        }

        self.settings.ui_scale = actual;
        self.settings.save();
    }

    fn poll_system_theme(&mut self, ctx: &egui::Context) {
        if self.settings.theme != ThemePreference::System {
            self.watcher = None;
            return;
        }

        let mut changed = false;

        if let Some(watcher) = &self.watcher {
            while let Ok(mode) = watcher.try_recv() {
                if let Some(dark) = settings::mode_to_dark(mode)
                    && self.system_dark != Some(dark)
                {
                    self.system_dark = Some(dark);
                    changed = true;
                }
            }
        } else if self.last_theme_check.elapsed() >= Duration::from_secs(3) {
            self.last_theme_check = Instant::now();
            let dark = settings::detect_system_dark();
            if dark != self.system_dark {
                self.system_dark = dark;
                changed = true;
            }
        }

        if changed {
            let theme = self.settings.theme.resolve(self.system_dark);
            if theme != self.theme {
                self.theme = theme;
                theme::set(ctx, theme);
            }
        }

        // Poll the portal watcher, or retry detection when the portal is absent.
        ctx.request_repaint_after(Duration::from_secs(2));
    }

    fn apply_theme_preference(&mut self, ctx: &egui::Context) {
        if self.settings.theme == ThemePreference::System {
            self.system_dark = settings::detect_system_dark();
            self.watcher = settings::watch_system_theme();
            self.last_theme_check = Instant::now();
        } else {
            self.watcher = None;
        }

        self.theme = self.settings.theme.resolve(self.system_dark);
        theme::set(ctx, self.theme);
        self.settings.save();
    }

    // -------------------------------------------------------------- instance

    fn poll_incoming(&mut self, ctx: &egui::Context) {
        let mut received = Vec::new();
        if let Some(receiver) = &self.incoming {
            while let Ok(paths) = receiver.try_recv() {
                received.push(paths);
            }
        }

        let had_request = !received.is_empty();
        for paths in received {
            if paths.is_empty() {
                continue;
            }

            self.incoming_files.extend(paths);
            self.incoming_error = None;
        }

        if self.files.is_empty() && !self.incoming_files.is_empty() {
            let paths = std::mem::take(&mut self.incoming_files);
            self.add_paths(paths);
        }

        if had_request {
            Self::focus_window(ctx);
        }
    }

    fn focus_window(ctx: &egui::Context) {
        // Wayland refuses focus requests from background windows and cannot
        // unminimize. In both backends, ask for attention as a fallback.
        if !is_wayland_session() {
            ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
        }
        ctx.send_viewport_cmd(ViewportCommand::RequestUserAttention(
            egui::UserAttentionType::Critical,
        ));
        ctx.send_viewport_cmd(ViewportCommand::Focus);
    }

    /// Modals that must delay the incoming-files prompt. This is broader than
    /// the shortcut guard so the prompt never stacks on another modal.
    fn other_modal_open(&self) -> bool {
        self.modals.settings
            || self.modals.about
            || self.modals.validation
            || self.rule_settings.is_some()
            || self.tools_open
            || self.preset_ui.open
            || self.preset_delete.is_some()
            || self.confirm_rename_open
            || self.rename_error.is_some()
            || self.rename_summary.is_some()
    }

    fn incoming_modal(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        if self.incoming_files.is_empty()
            || self.other_modal_open()
            || self.pending_window.is_some()
        {
            return;
        }

        let palette = self.palette();
        let existing = self.files.len();
        let incoming = self.incoming_files.len();
        let mut replace = false;
        let mut new_window = false;
        let mut cancel = false;

        egui::Modal::new(egui::Id::unique("incoming_files_modal"))
            .frame(modal_frame(&palette))
            .show(ctx, |ui| {
                ui.set_width(480.0);

                ui.label(
                    RichText::new("Files already open")
                        .font(FontId::new(21.0, semibold()))
                        .color(palette.text),
                );
                ui.add_space(8.0);
                ui.label(
                    RichText::new(format!(
                        "This window already has {existing} {}. {incoming} new {} opened from \
                         another window.",
                        plural(existing, "file", "files"),
                        plural(incoming, "file was", "files were"),
                    ))
                    .size(13.5)
                    .color(palette.text),
                );
                ui.add_space(8.0);
                ui.label(
                    RichText::new(
                        "Replace the current list, or open the new files in a separate window.",
                    )
                    .size(13.0)
                    .color(palette.secondary),
                );

                if let Some(error) = &self.incoming_error {
                    ui.add_space(8.0);
                    ui.label(RichText::new(error).size(12.5).color(palette.danger));
                }

                ui.add_space(20.0);
                ui.separator();
                ui.add_space(12.0);

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add(
                            Button::new(RichText::new("Replace List").color(palette.on_accent))
                                .fill(palette.accent)
                                .corner_radius(6)
                                .min_size(vec2(120.0, 32.0)),
                        )
                        .clicked()
                    {
                        replace = true;
                    }

                    if ui.button("Open in New Window").clicked() {
                        new_window = true;
                    }

                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
            });

        // Clicking the backdrop must not dismiss a decision this important.
        // Escape remains an explicit cancel; a popup gets it first.
        let escape = !egui::Popup::is_any_open(ctx)
            && ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape));
        if escape {
            cancel = true;
        }

        if replace {
            self.incoming_error = None;
            let paths = std::mem::take(&mut self.incoming_files);
            self.clear_files();
            self.add_paths(paths);
            Self::focus_window(ctx);
        } else if new_window {
            let paths = std::mem::take(&mut self.incoming_files);
            frame.request_activation_token();
            self.pending_window = Some(PendingWindow {
                paths,
                requested_at: Instant::now(),
            });
            self.incoming_error = None;
        } else if cancel {
            self.incoming_error = None;
            self.incoming_files.clear();
        }
    }

    fn poll_pending_window(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        if self.pending_window.is_none() {
            // Discard a late token so a later request cannot consume it.
            let _ = frame.take_activation_token();
            return;
        }

        let token = frame.take_activation_token();
        let expired = self
            .pending_window
            .as_ref()
            .is_some_and(|pending| pending.requested_at.elapsed() >= WINDOW_TOKEN_TIMEOUT);
        if token.is_none() && !expired {
            ctx.request_repaint_after(Duration::from_millis(50));
            return;
        }

        let Some(pending) = self.pending_window.take() else {
            return;
        };
        match Self::open_new_instance(&pending.paths, token.as_deref()) {
            Ok(()) => self.incoming_error = None,
            Err(error) => {
                self.incoming_error = Some(error);
                // Requests that arrived while the child was being prepared
                // must not be dropped along with the failed spawn.
                let mut paths = pending.paths;
                paths.append(&mut self.incoming_files);
                self.incoming_files = paths;
            }
        }
    }

    fn open_new_instance(paths: &[PathBuf], activation_token: Option<&str>) -> Result<(), String> {
        let launcher = crate::integration::launcher()
            .ok_or_else(|| "Could not locate the Rename RX executable.".to_owned())?;
        new_instance_command(launcher, paths, activation_token)
            .spawn()
            .map(|_child| ())
            .map_err(|error| format!("Could not open a new window: {error}"))
    }

    // ---------------------------------------------------------------- files

    fn pick_files(&mut self) {
        let Some(paths) = rfd::FileDialog::new().set_title("Add Files").pick_files() else {
            return;
        };

        self.add_paths(paths);
    }

    fn add_paths(&mut self, paths: impl IntoIterator<Item = PathBuf>) {
        let mut seen: HashSet<PathBuf> = self.files.iter().map(|file| file.path.clone()).collect();
        let mut added = 0usize;
        let mut duplicates = 0usize;
        let mut folders = 0usize;
        let mut failed = 0usize;

        for path in paths {
            let absolute = std::path::absolute(&path).unwrap_or(path);

            if std::fs::symlink_metadata(&absolute).is_ok_and(|metadata| metadata.is_dir()) {
                folders += 1;
                continue;
            }

            if !seen.insert(absolute.clone()) {
                duplicates += 1;
                continue;
            }

            match FileEntry::read(self.next_file_id, absolute.clone()) {
                Ok(file) => {
                    self.next_file_id += 1;
                    self.files.push(file);
                    added += 1;
                }
                Err(error) => {
                    failed += 1;
                    log::warn!("could not read {}: {error}", absolute.display());
                }
            }
        }

        if added > 0 {
            self.selected.clear();
            self.selection_anchor = None;
        }

        self.preview.dirty = true;
        self.status = add_status(added, duplicates, folders, failed);
    }

    fn remove_selected(&mut self) {
        let selected = std::mem::take(&mut self.selected);
        let before = self.files.len();
        self.files.retain(|file| !selected.contains(&file.id));
        let removed = before - self.files.len();

        self.selection_anchor = None;
        self.preview.dirty = true;
        self.last_rename = None;
        if removed > 0 {
            self.status = format!("{removed} {} removed", plural(removed, "file", "files"));
        }
    }

    fn clear_files(&mut self) {
        if self.files.is_empty() {
            return;
        }

        self.files.clear();
        self.selected.clear();
        self.selection_anchor = None;
        self.preview.dirty = true;
        self.last_rename = None;
        self.status = String::from("File list cleared");
    }

    fn select_row(&mut self, id: FileId, display_index: usize, modifiers: Modifiers) {
        if modifiers.shift
            && let Some(anchor) = self.selection_anchor
        {
            let (start, end) = if anchor <= display_index {
                (anchor, display_index)
            } else {
                (display_index, anchor)
            };

            let ids: Vec<FileId> = self
                .preview
                .order
                .get(start..=end)
                .unwrap_or_default()
                .iter()
                .filter_map(|&file_index| self.files.get(file_index).map(|file| file.id))
                .collect();

            if !modifiers.command && !modifiers.ctrl {
                self.selected.clear();
            }

            self.selected.extend(ids);
            return;
        }

        if modifiers.command || modifiers.ctrl {
            if !self.selected.remove(&id) {
                self.selected.insert(id);
            }
            self.selection_anchor = Some(display_index);
        } else {
            self.selected.clear();
            self.selected.insert(id);
            self.selection_anchor = Some(display_index);
        }
    }

    fn select_file_by_id(&mut self, id: FileId) {
        if let Some(position) = self
            .preview
            .order
            .iter()
            .position(|&index| self.files.get(index).is_some_and(|file| file.id == id))
        {
            self.selected.clear();
            self.selected.insert(id);
            self.selection_anchor = Some(position);
        }
    }

    fn recompute_preview(&mut self) {
        let result = build_preview(&self.files, &self.rules);
        self.preview.order = result.order;
        self.preview.previews = result.previews;
        self.preview.report = result.report;
        self.preview.dirty = false;
    }

    fn handle_rename_request(&mut self) {
        if self.files.is_empty() {
            return;
        }

        if self.preview.report.errors() > 0 {
            self.modals.validation = true;
            return;
        }

        if self.preview.report.warnings() > 0 {
            self.confirm_rename_open = true;
            return;
        }

        self.perform_rename();
    }

    fn perform_rename(&mut self) {
        let steps = plan_steps(&self.files, &self.preview.previews, &self.preview.order);

        if steps.is_empty() {
            self.status = String::from("Nothing to rename");
            return;
        }

        match execute_rename(&steps) {
            Ok(outcomes) => {
                let renamed = outcomes.len();
                let failures = self.reload_from_outcomes(&outcomes);
                let summary = RenameSummary { renamed, failures };
                self.status = summary.status_line();
                self.last_rename = Some(outcomes);
                self.rename_summary = Some(summary);
            }
            Err(error) => {
                self.status = String::from("Rename failed");
                self.rename_error = Some(error.to_string());
            }
        }
    }

    fn undo_last_rename(&mut self) {
        let Some(outcomes) = self.last_rename.take() else {
            return;
        };

        let steps: Vec<RenameStep> = outcomes
            .iter()
            .map(|outcome| RenameStep {
                from: outcome.renamed.clone(),
                to: outcome.original.clone(),
            })
            .collect();

        match execute_rename(&steps) {
            Ok(reverse) => {
                self.reload_from_outcomes(&reverse);
                self.status = format!(
                    "{} {} restored",
                    reverse.len(),
                    plural(reverse.len(), "file", "files")
                );
            }
            Err(error) => {
                self.last_rename = Some(outcomes);
                self.status = String::from("Undo failed");
                self.rename_error = Some(error.to_string());
            }
        }
    }

    /// Re-read the batch after a rename and return how many entries could not
    /// be reloaded.
    fn reload_from_outcomes(&mut self, outcomes: &[RenameOutcome]) -> usize {
        let renamed: HashMap<PathBuf, PathBuf> = outcomes
            .iter()
            .map(|outcome| (outcome.original.clone(), outcome.renamed.clone()))
            .collect();

        let old_files = std::mem::take(&mut self.files);
        let mut new_files = Vec::with_capacity(old_files.len());
        let mut failures = 0;

        for file in old_files {
            let path = renamed
                .get(&file.path)
                .cloned()
                .unwrap_or_else(|| file.path.clone());
            match FileEntry::read(file.id, path) {
                Ok(entry) => new_files.push(entry),
                Err(error) => {
                    failures += 1;
                    log::warn!("could not reload {}: {error}", file.path.display());
                }
            }
        }

        self.files = new_files;
        self.selected.clear();
        self.selection_anchor = None;
        self.preview.dirty = true;
        failures
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        if self.modals.settings
            || self.modals.about
            || self.modals.validation
            || self.rule_settings.is_some()
            || self.tools_open
            || self.confirm_rename_open
            || self.rename_error.is_some()
            || self.rename_summary.is_some()
            || !self.incoming_files.is_empty()
            || egui::Popup::is_any_open(ctx)
        {
            return;
        }

        let has_focus = ctx.egui_wants_keyboard_input();
        let (delete, select_all, escape, open, undo, rename) = ctx.input_mut(|input| {
            let delete = !has_focus
                && (input.consume_key(Modifiers::NONE, Key::Delete)
                    || input.consume_key(Modifiers::NONE, Key::Backspace));
            let select_all = !has_focus && input.consume_key(Modifiers::COMMAND, Key::A);
            let escape = !has_focus && input.consume_key(Modifiers::NONE, Key::Escape);
            let open = input.consume_key(Modifiers::COMMAND, Key::O);
            let undo = !has_focus && input.consume_key(Modifiers::COMMAND, Key::Z);
            let rename = !has_focus && input.consume_key(Modifiers::COMMAND, Key::Enter);

            (delete, select_all, escape, open, undo, rename)
        });

        if open {
            self.requests.add_files = true;
        }

        if escape {
            self.selected.clear();
            self.selection_anchor = None;
        }

        if !has_focus && delete && !self.selected.is_empty() {
            self.remove_selected();
        }

        if !has_focus && select_all && !self.files.is_empty() {
            self.selected = self.files.iter().map(|file| file.id).collect();
        }

        if !has_focus && undo {
            self.undo_last_rename();
        }

        if !has_focus && rename {
            self.requests.rename = true;
        }
    }

    fn handle_dropped_files(&mut self, ctx: &egui::Context) {
        let dropped: Vec<PathBuf> = ctx.input(|input| {
            input
                .raw
                .dropped_files
                .iter()
                .map(|file| file.path().to_owned())
                .collect()
        });

        if !dropped.is_empty() {
            self.add_paths(dropped);
        }
    }

    // ---------------------------------------------------------------- header

    /// Corners stay square when the window cannot be transparent.
    fn window_corner_radius(&self, ctx: &egui::Context) -> u8 {
        match self.window_surface {
            WindowSurface::Transparent => WindowCorners::from_context(ctx).radius(),
            WindowSurface::Opaque => 0,
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "egui layout reads as one declarative block; splitting it scatters widget order"
    )]
    fn header(&mut self, ui: &mut Ui) {
        let palette = self.palette();
        let has_files = !self.files.is_empty();
        let has_selection = !self.selected.is_empty();
        let errors = self.preview.report.errors();
        let warnings = self.preview.report.warnings();
        let issue_count = errors + warnings;
        let can_undo = self.last_rename.is_some();
        let radius = self.window_corner_radius(ui.ctx());

        egui::Panel::top("headerbar")
            .exact_size(theme::HEADER_HEIGHT)
            .show_separator_line(false)
            .frame(
                Frame::new()
                    .fill(palette.header)
                    .corner_radius(CornerRadius {
                        nw: radius,
                        ne: radius,
                        sw: 0,
                        se: 0,
                    })
                    .inner_margin(Margin::symmetric(12, 7)),
            )
            .show(ui, |ui| {
                let panel_rect = ui.clip_rect();
                let custom_chrome =
                    self.settings.window_controls.resolved() == WindowControlsStyle::Adwaita;
                let mut drag_left = panel_rect.left();
                let mut drag_right = panel_rect.right();

                ui.horizontal(|ui| {
                    let add_files = ui.add(
                        Button::new(RichText::new("Add Files").color(palette.on_accent))
                            .fill(palette.accent)
                            .corner_radius(6)
                            .min_size(vec2(104.0, 32.0)),
                    );
                    drag_left = add_files.rect.right() + 8.0;
                    if add_files
                        .on_hover_text("Add files to rename (Ctrl+O)")
                        .clicked()
                    {
                        self.requests.add_files = true;
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let window_style = self.settings.window_controls.resolved();
                        if window_style == WindowControlsStyle::Adwaita {
                            let maximized = ui
                                .ctx()
                                .input(|input| input.viewport().maximized.unwrap_or(false));

                            if window_control_button(ui, &palette, WindowControlIcon::Close) {
                                ui.ctx().send_viewport_cmd(ViewportCommand::Close);
                            }
                            if window_control_button(
                                ui,
                                &palette,
                                WindowControlIcon::Maximize(maximized),
                            ) {
                                ui.ctx()
                                    .send_viewport_cmd(ViewportCommand::Maximized(!maximized));
                            }
                            if window_control_button(ui, &palette, WindowControlIcon::Minimize) {
                                ui.ctx().send_viewport_cmd(ViewportCommand::Minimized(true));
                            }
                        }

                        let menu = egui::containers::menu::MenuButton::from_button(
                            Button::new(RichText::new("≡").size(19.0)).frame(false),
                        )
                        .ui(ui, |ui| {
                            ui.set_min_width(210.0);

                            if ui
                                .add_enabled(can_undo, Button::new("Undo Rename"))
                                .on_hover_text("Ctrl+Z")
                                .on_disabled_hover_text("No rename to undo")
                                .clicked()
                            {
                                self.undo_last_rename();
                                ui.close();
                            }

                            ui.separator();

                            if ui
                                .add_enabled(has_selection, Button::new("Remove Selected"))
                                .on_disabled_hover_text("Select files first")
                                .clicked()
                            {
                                self.remove_selected();
                                ui.close();
                            }

                            if ui
                                .add_enabled(has_files, Button::new("Clear List"))
                                .clicked()
                            {
                                self.clear_files();
                                ui.close();
                            }

                            ui.separator();

                            if ui.button("Settings").clicked() {
                                self.modals.settings = true;
                                ui.close();
                            }

                            ui.separator();

                            if ui.button("About Rename RX").clicked() {
                                self.modals.about = true;
                                ui.close();
                            }
                        });
                        menu.0.on_hover_text("Main menu");

                        let validity_label = if issue_count == 0 {
                            "Validity".to_owned()
                        } else {
                            format!("Validity ({issue_count})")
                        };
                        let validity_color = if errors > 0 {
                            palette.danger
                        } else if warnings > 0 {
                            palette.warning
                        } else {
                            palette.text
                        };

                        let validity = ui.add_enabled(
                            has_files,
                            Button::new(RichText::new(validity_label).color(validity_color)),
                        );
                        if validity.clicked() {
                            self.modals.validation = true;
                        }
                        if has_files {
                            validity.on_hover_text(format!(
                                "{errors} {}, {warnings} {}",
                                plural(errors, "error", "errors"),
                                plural(warnings, "warning", "warnings")
                            ));
                        } else {
                            validity.on_disabled_hover_text("Add files first");
                        }

                        let presets = ui.add(Button::new("Presets"));
                        if presets.clicked() {
                            self.preset_ui.open = true;
                            self.preset_selected = None;
                            self.preset_ui.name_open = false;
                            self.preset_name.clear();
                            self.preset_error = None;
                            self.preset_notice = None;
                            self.preset_delete = None;
                        }
                        presets.on_hover_text("Saved rule presets");

                        let tools = ui.add(Button::new("Tools"));
                        if tools.clicked() {
                            self.tools_open = true;
                        }
                        let tools_left = tools.rect.left();
                        tools.on_hover_text("Choose which tools to show");
                        drag_right = tools_left - 8.0;
                    });
                });

                if custom_chrome {
                    let drag_rect = Rect::from_min_max(
                        pos2(drag_left, panel_rect.top() + 6.0),
                        pos2(drag_right, panel_rect.bottom()),
                    );
                    let drag_response = ui.interact(
                        drag_rect,
                        egui::Id::unique("titlebar_drag"),
                        Sense::click_and_drag(),
                    );
                    if drag_response.drag_started() {
                        ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag);
                    }
                    if drag_response.double_clicked() {
                        let maximized = ui
                            .ctx()
                            .input(|input| input.viewport().maximized.unwrap_or(false));
                        ui.ctx()
                            .send_viewport_cmd(ViewportCommand::Maximized(!maximized));
                    }
                }

                ui.painter().text(
                    panel_rect.center(),
                    Align2::CENTER_CENTER,
                    "Rename RX",
                    FontId::new(15.0, semibold()),
                    palette.text,
                );
                ui.painter().hline(
                    panel_rect.x_range(),
                    panel_rect.bottom() - 0.5,
                    Stroke::new(1.0, palette.border),
                );
            });
    }

    // ---------------------------------------------------------------- rules

    fn rules_panel(&mut self, ui: &mut Ui) -> bool {
        let palette = self.palette();
        let content_height = ui.ctx().content_rect().height();
        let default_height = (content_height * 0.60).clamp(240.0, 500.0);
        let max_height = (content_height * 0.72).max(240.0);
        let mut changed = false;
        let mut open_settings = self.rule_settings;

        egui::Panel::top("rules_panel")
            .resizable(true)
            .default_size(default_height)
            .min_size(110.0)
            .max_size(max_height)
            .show_separator_line(false)
            .frame(
                Frame::new()
                    .fill(palette.background)
                    .inner_margin(Margin::symmetric(12, 6)),
            )
            .show(ui, |ui| {
                let panel_rect = ui.clip_rect();

                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        style_controls(ui, &palette);
                        ui.spacing_mut().item_spacing.y = 4.0;

                        let regular_name_width = ui
                            .painter()
                            .layout_no_wrap(
                                "Regular Expression".to_owned(),
                                FontId::new(13.5, FontFamily::Proportional),
                                palette.text,
                            )
                            .size()
                            .x;
                        let semibold_name_width = ui
                            .painter()
                            .layout_no_wrap(
                                "Regular Expression".to_owned(),
                                FontId::new(13.5, semibold()),
                                palette.text,
                            )
                            .size()
                            .x;
                        let name_width = regular_name_width.max(semibold_name_width);
                        let gap = 8.0;
                        let name_column = (ui.spacing().icon_width
                            + ui.spacing().icon_spacing
                            + ui.spacing().item_spacing.x
                            + name_width
                            + 8.0)
                            .ceil();
                        let settings_column = 24.0;
                        let available = ui.available_width();
                        let controls_column = (available
                            - name_column
                            - settings_column
                            - RULE_ACTIONS_WIDTH
                            - 3.0 * gap)
                            .max(120.0);
                        let columns = RuleColumns {
                            name: name_column,
                            controls: controls_column,
                            settings: settings_column,
                            actions: RULE_ACTIONS_WIDTH,
                            gap,
                        };

                        let hidden = self.settings.hidden_tools.clone();

                        if Tool::ALL.iter().all(|tool| hidden.contains(tool)) {
                            ui.add_space(8.0);
                            ui.label(
                                RichText::new(
                                    "All tools are hidden. Use Tools to show them again.",
                                )
                                .size(12.0)
                                .color(palette.secondary),
                            );
                            ui.add_space(4.0);
                        }

                        changed |= rule_rows(
                            ui,
                            &palette,
                            columns,
                            &mut self.rules,
                            &mut open_settings,
                            &hidden,
                        );
                    });

                ui.painter().hline(
                    panel_rect.x_range(),
                    panel_rect.bottom() - 0.5,
                    Stroke::new(1.0, palette.border),
                );
            });

        self.rule_settings = open_settings;
        changed
    }

    // ---------------------------------------------------------------- table

    fn central(&mut self, ui: &mut Ui) {
        let has_files = !self.files.is_empty();

        egui::CentralPanel::default()
            .frame(Frame::new().fill(self.palette().background))
            .show(ui, |ui| {
                if has_files {
                    self.file_table(ui);
                } else {
                    self.empty_state(ui);
                }
            });
    }

    fn file_table(&mut self, ui: &mut Ui) {
        let palette = self.palette();
        let modifiers = ui.input(|input| input.modifiers);
        let mut clicked: Option<(FileId, usize)> = None;

        // The table is for selection, not for selecting text. This also avoids
        // the I-beam cursor and text-selection mode stealing clicks from rows.
        ui.style_mut().interaction.selectable_labels = false;

        let table_rect = ui.available_rect_before_wrap();
        let spacing = ui.spacing().item_spacing.x;
        let table_width = table_rect.width() - ui.spacing().scroll.allocated_width();
        let max_original_width = original_column_max_width(table_width, spacing);
        let original_width =
            ORIGINAL_COLUMN_DEFAULT_WIDTH.clamp(ORIGINAL_COLUMN_MIN_WIDTH, max_original_width);
        let created_width = self
            .created_column_width
            .clamp(CREATED_COLUMN_MIN_WIDTH, CREATED_COLUMN_MAX_WIDTH);
        let resize_id = ui.make_persistent_id("created_column_resize");
        // egui_extras stores absolute column widths. Reset them when the table
        // shrinks so the stored widths cannot overflow the new area.
        let reset_widths =
            self.last_file_table_width > 0.0 && table_width < self.last_file_table_width - 0.5;
        self.last_file_table_width = table_width;
        let mut header_rects = [Rect::NOTHING; 5];

        let table_top = ui.cursor().top();
        let table_bottom = ui
            .scope(|ui| {
                // egui_extras paints the native separators with these strokes.
                let visuals = ui.visuals_mut();
                visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, palette.grid);
                visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, palette.accent);
                visuals.widgets.active.bg_stroke = Stroke::new(1.0, palette.accent);

                let context = FileTableContext {
                    files: &self.files,
                    selected: &self.selected,
                    order: &self.preview.order,
                    previews: &self.preview.previews,
                    palette: &palette,
                };

                let builder = TableBuilder::new(ui)
                    .id_salt("file_table")
                    .striped(false)
                    .resizable(true)
                    .sense(Sense::click())
                    .cell_layout(Layout::left_to_right(Align::Center))
                    .column(
                        Column::initial(INDEX_COLUMN_DEFAULT_WIDTH)
                            .range(INDEX_COLUMN_MIN_WIDTH..=INDEX_COLUMN_MAX_WIDTH)
                            .clip(true),
                    )
                    .column(
                        Column::initial(original_width)
                            .range(ORIGINAL_COLUMN_MIN_WIDTH..=max_original_width)
                            .clip(true),
                    )
                    .column(
                        Column::initial(TYPE_COLUMN_DEFAULT_WIDTH)
                            .range(TYPE_COLUMN_MIN_WIDTH..=TYPE_COLUMN_MAX_WIDTH)
                            .clip(true),
                    )
                    .column(
                        Column::remainder()
                            .at_least(PREVIEW_MIN_WIDTH)
                            .clip(true)
                            .resizable(false),
                    )
                    .column(
                        Column::initial(created_width)
                            .range(CREATED_COLUMN_MIN_WIDTH..=CREATED_COLUMN_MAX_WIDTH)
                            .clip(true)
                            .resizable(false),
                    );

                if reset_widths {
                    builder.reset();
                }

                builder
                    .header(TABLE_HEADER_HEIGHT, |header| {
                        header_rects = file_table_header(header, &context);
                    })
                    .body(|body| {
                        body.rows(ROW_HEIGHT, context.order.len(), |row| {
                            if let Some(click) = file_table_row(row, &context) {
                                clicked = Some(click);
                            }
                        });
                    });

                ui.min_rect().bottom()
            })
            .inner;

        if let Some((id, display_index)) = clicked
            && !pointer_on_column_separator(ui, &header_rects, spacing)
        {
            self.select_row(id, display_index, modifiers);
        }

        if header_rects[4].is_positive() {
            let boundary_x = header_rects[4].left() - spacing * 0.5;
            let handle_rect = Rect::from_x_y_ranges(
                (boundary_x - COLUMN_RESIZE_GRAB_WIDTH * 0.5)
                    ..=(boundary_x + COLUMN_RESIZE_GRAB_WIDTH * 0.5),
                table_top..=table_bottom,
            );
            self.resize_created_column(ui, resize_id, handle_rect, boundary_x, &palette);
        }
    }

    fn resize_created_column(
        &mut self,
        ui: &mut Ui,
        resize_id: egui::Id,
        handle_rect: Rect,
        boundary_x: f32,
        palette: &Palette,
    ) {
        let response = ui.interact(handle_rect, resize_id, Sense::click_and_drag());

        if response.dragged() {
            self.created_column_width =
                resized_created_width(self.created_column_width, response.drag_delta().x);
            ui.ctx().request_repaint();
        } else if response.double_clicked() {
            self.created_column_width = CREATED_COLUMN_DEFAULT_WIDTH;
            ui.ctx().request_repaint();
        }

        if response.hovered() || response.dragged() {
            ui.ctx().set_cursor_icon(CursorIcon::ResizeColumn);
        }

        let stroke = if response.hovered() || response.dragged() {
            Stroke::new(1.0, palette.accent)
        } else {
            Stroke::new(1.0, palette.grid)
        };
        ui.painter()
            .vline(boundary_x, handle_rect.y_range(), stroke);
    }

    fn empty_state(&self, ui: &mut Ui) {
        let palette = self.palette();
        let top_space = ((ui.available_height() - 260.0) * 0.42).max(32.0);

        ui.add_space(top_space);
        ui.vertical_centered(|ui| {
            paint_empty_icon(ui, &palette);
            ui.add_space(20.0);

            ui.label(
                RichText::new("No files added")
                    .font(FontId::new(21.0, semibold()))
                    .color(palette.text),
            );
            ui.add_space(4.0);
            ui.label(
                RichText::new("Drop files here or use Add Files above.")
                    .size(14.0)
                    .color(palette.secondary),
            );
        });
    }

    // ---------------------------------------------------------------- footer

    fn footer(&mut self, ui: &mut Ui) {
        let palette = self.palette();
        let radius = self.window_corner_radius(ui.ctx());
        let file_count = self.files.len();
        let selected_count = self.selected.len();
        let has_files = file_count > 0;
        let errors = self.preview.report.errors();
        let warnings = self.preview.report.warnings();
        let count_text = if file_count == 0 {
            "0 files — No files selected".to_owned()
        } else if selected_count == 0 {
            format!(
                "{file_count} {} — No files selected",
                plural(file_count, "file", "files")
            )
        } else {
            format!(
                "{file_count} {} — {selected_count} selected",
                plural(file_count, "file", "files")
            )
        };
        let rename_hint = if errors > 0 {
            format!(
                "{errors} {} block renaming; open Validity to review them",
                plural(errors, "error", "errors")
            )
        } else if warnings > 0 {
            format!(
                "{warnings} {} to review before renaming",
                plural(warnings, "warning", "warnings")
            )
        } else {
            "Rename all files (Ctrl+Enter)".to_owned()
        };
        let mut rename_clicked = false;

        egui::Panel::bottom("footer")
            .exact_size(theme::FOOTER_HEIGHT)
            .show_separator_line(false)
            .frame(
                Frame::new()
                    .fill(palette.header)
                    .corner_radius(CornerRadius {
                        nw: 0,
                        ne: 0,
                        sw: radius,
                        se: radius,
                    })
                    .inner_margin(Margin::symmetric(16, 10)),
            )
            .show(ui, |ui| {
                let panel_rect = ui.clip_rect();
                let content_rect = ui.max_rect();

                ui.painter().hline(
                    panel_rect.x_range(),
                    panel_rect.top() + 0.5,
                    Stroke::new(1.0, palette.border),
                );

                ui.painter().text(
                    pos2(content_rect.left(), content_rect.center().y),
                    Align2::LEFT_CENTER,
                    &count_text,
                    FontId::proportional(13.0),
                    palette.secondary,
                );

                let rename_rect = Rect::from_center_size(content_rect.center(), vec2(168.0, 32.0));
                ui.add_enabled_ui(has_files, |ui| {
                    let response = ui.put(
                        rename_rect,
                        Button::new(RichText::new("Rename").color(palette.on_accent))
                            .fill(palette.accent)
                            .corner_radius(6),
                    );

                    if response.clicked() {
                        rename_clicked = true;
                    }

                    if has_files {
                        response.on_hover_text(rename_hint);
                    } else {
                        response.on_disabled_hover_text("Add files to rename");
                    }
                });

                ui.painter().text(
                    pos2(content_rect.right(), content_rect.center().y),
                    Align2::RIGHT_CENTER,
                    &self.status,
                    FontId::proportional(12.0),
                    palette.secondary,
                );
            });

        if rename_clicked {
            self.requests.rename = true;
        }
    }

    // ------------------------------------------------------------- dialogs

    #[expect(
        clippy::too_many_lines,
        reason = "egui layout reads as one declarative block; splitting it scatters widget order"
    )]
    fn settings_modal(&mut self, ctx: &egui::Context) {
        if !self.modals.settings {
            return;
        }

        let palette = self.palette();
        let mut open = self.modals.settings;
        let mut preference = self.settings.theme;
        let mut window_controls = self.settings.window_controls;
        let mut ui_scale = self.settings.ui_scale;
        let desktop_state = crate::desktop::state();
        let legacy_launcher = crate::desktop::legacy_launcher();
        let nemo_state = crate::nemo::state();
        let nautilus_state = crate::nautilus::state();
        let nautilus_python = crate::nautilus::python_support_available();
        let thunar_state = crate::thunar::state();
        let dolphin_state = crate::dolphin::state();
        let mut desktop_notice = self.desktop_notice.take();
        let mut file_manager_notice = self.file_manager_notice.take();

        let modal = egui::Modal::new(egui::Id::unique("settings_modal"))
            .frame(modal_frame(&palette))
            .show(ctx, |ui| {
                ui.set_width(380.0);

                ui.label(
                    RichText::new("Settings")
                        .font(FontId::new(21.0, semibold()))
                        .color(palette.text),
                );
                ui.add_space(18.0);

                egui::ScrollArea::vertical()
                    .max_height((ctx.content_rect().height() - 230.0).max(180.0))
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new("Appearance")
                                .font(FontId::new(13.0, semibold()))
                                .color(palette.secondary),
                        );
                        ui.add_space(6.0);

                        ui.scope(|ui| {
                            style_controls(ui, &palette);

                            for option in ThemePreference::ALL {
                                ui.radio_value(&mut preference, option, option.label());
                            }
                        });

                        ui.add_space(6.0);
                        ui.label(
                            RichText::new(
                                "System follows the desktop's light or dark preference. \
                                 If the desktop does not report one, Rename RX uses dark.",
                            )
                            .size(12.0)
                            .color(palette.secondary),
                        );

                        ui.add_space(12.0);
                        ui.label(
                            RichText::new("Interface size")
                                .size(13.0)
                                .color(palette.text),
                        );
                        ui.add_space(4.0);
                        ui.scope(|ui| {
                            style_controls(ui, &palette);
                            ComboBox::from_id_salt("ui_scale_modal")
                                .selected_text(ui_scale.label())
                                .width(130.0)
                                .show_ui(ui, |ui| {
                                    for scale in UiScale::ALL {
                                        ui.selectable_value(&mut ui_scale, scale, scale.label());
                                    }
                                });
                        });
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(
                                "Scales the whole interface, including text and controls.",
                            )
                            .size(12.0)
                            .color(palette.secondary),
                        );

                        ui.add_space(18.0);
                        ui.label(
                            RichText::new("Window")
                                .font(FontId::new(13.0, semibold()))
                                .color(palette.secondary),
                        );
                        ui.add_space(6.0);

                        ui.scope(|ui| {
                            style_controls(ui, &palette);
                            ComboBox::from_id_salt("window_controls_modal")
                                .selected_text(window_controls.label())
                                .width(220.0)
                                .show_ui(ui, |ui| {
                                    for style in WindowControlsStyle::ALL {
                                        ui.selectable_value(
                                            &mut window_controls,
                                            style,
                                            style.label(),
                                        );
                                    }
                                });
                        });
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(
                                "Automatic uses the platform default. \
                                 Windows and macOS styles will be added later.",
                            )
                            .size(12.0)
                            .color(palette.secondary),
                        );

                        ui.add_space(18.0);
                        ui.label(
                            RichText::new("Desktop integration")
                                .font(FontId::new(13.0, semibold()))
                                .color(palette.secondary),
                        );
                        ui.add_space(6.0);

                        ui.scope(|ui| {
                            style_controls(ui, &palette);

                            match &desktop_state {
                                Some(state) if state.current => {
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new("Applications menu entry installed.")
                                                .size(12.5)
                                                .color(palette.secondary),
                                        );
                                        if ui.button("Remove").clicked() {
                                            desktop_notice = Some(remove_desktop_notice());
                                        }
                                    });
                                }
                                Some(_) => {
                                    ui.horizontal(|ui| {
                                        if ui.button("Update Desktop Entry").clicked() {
                                            desktop_notice = Some(install_desktop_notice());
                                        }
                                        if ui.button("Remove").clicked() {
                                            desktop_notice = Some(remove_desktop_notice());
                                        }
                                    });
                                }
                                None => {
                                    if ui.button("Add to Applications Menu").clicked() {
                                        desktop_notice = Some(install_desktop_notice());
                                    }
                                }
                            }
                        });
                        if let Some(notice) = &desktop_notice {
                            ui.add_space(4.0);
                            ui.label(RichText::new(&notice.text).size(12.0).color(
                                if notice.error {
                                    palette.danger
                                } else {
                                    palette.secondary
                                },
                            ));
                        }

                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(
                                "Adds the Rename RX icon and launcher so GNOME groups its \
                                 windows under one icon. Use Update after moving the AppImage.",
                            )
                            .size(12.0)
                            .color(palette.secondary),
                        );

                        if legacy_launcher.is_some() {
                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new("An older launcher entry was found.")
                                        .size(12.0)
                                        .color(palette.secondary),
                                );
                                if ui.button("Remove Old Launcher").clicked() {
                                    desktop_notice = Some(remove_legacy_launcher_notice());
                                }
                            });
                        }

                        ui.add_space(18.0);
                        ui.label(
                            RichText::new("File manager integration")
                                .font(FontId::new(13.0, semibold()))
                                .color(palette.secondary),
                        );
                        ui.add_space(6.0);

                        ui.scope(|ui| {
                            style_controls(ui, &palette);

                            let managers: [FileManagerRow<'_>; 4] = [
                                FileManagerRow {
                                    name: "Nemo",
                                    current: nemo_state.as_ref().map(|state| state.current),
                                    available: true,
                                    install: install_nemo_notice,
                                    remove: remove_nemo_notice,
                                },
                                FileManagerRow {
                                    name: "Nautilus",
                                    current: nautilus_state.as_ref().map(|state| state.current),
                                    available: nautilus_python,
                                    install: install_nautilus_notice,
                                    remove: remove_nautilus_notice,
                                },
                                FileManagerRow {
                                    name: "Thunar",
                                    current: thunar_state.as_ref().map(|state| state.current),
                                    available: true,
                                    install: install_thunar_notice,
                                    remove: remove_thunar_notice,
                                },
                                FileManagerRow {
                                    name: "Dolphin",
                                    current: dolphin_state.as_ref().map(|state| state.current),
                                    available: true,
                                    install: install_dolphin_notice,
                                    remove: remove_dolphin_notice,
                                },
                            ];

                            for manager in managers {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(manager.name).size(13.0).color(palette.text),
                                    );

                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        match manager.current {
                                            Some(true) => {
                                                if ui.button("Remove").clicked() {
                                                    file_manager_notice = Some((manager.remove)());
                                                }
                                                ui.label(
                                                    RichText::new("Installed")
                                                        .size(12.0)
                                                        .color(palette.secondary),
                                                );
                                            }
                                            Some(false) => {
                                                if ui.button("Remove").clicked() {
                                                    file_manager_notice = Some((manager.remove)());
                                                }
                                                if ui.button("Update").clicked() {
                                                    file_manager_notice = Some((manager.install)());
                                                }
                                            }
                                            None => {
                                                let response = ui.add_enabled(
                                                    manager.available,
                                                    Button::new("Add"),
                                                );
                                                if response.clicked() {
                                                    file_manager_notice = Some((manager.install)());
                                                }
                                                if !manager.available {
                                                    response.on_disabled_hover_text(
                                                        "Requires python3-nautilus",
                                                    );
                                                }
                                            }
                                        }
                                    });
                                });
                                ui.add_space(2.0);
                            }
                        });

                        if !nautilus_python {
                            ui.add_space(2.0);
                            ui.label(
                                RichText::new(
                                    "Nautilus integration requires python3-nautilus \
                                     (Debian/Ubuntu) or nautilus-python (Fedora/Arch).",
                                )
                                .size(12.0)
                                .color(palette.warning),
                            );
                        }

                        if let Some(notice) = &file_manager_notice {
                            ui.add_space(4.0);
                            ui.label(RichText::new(&notice.text).size(12.0).color(
                                if notice.error {
                                    palette.danger
                                } else {
                                    palette.secondary
                                },
                            ));
                        }

                        ui.add_space(6.0);
                        ui.label(
                            RichText::new(
                                "These entries open the selected files in Rename RX from each \
                                 file manager's context menu. They follow the system language; \
                                 restart Nautilus or Thunar after changes. Use Update if the \
                                 AppImage moves.",
                            )
                            .size(12.0)
                            .color(palette.secondary),
                        );
                    });

                ui.add_space(20.0);
                ui.separator();
                ui.add_space(12.0);

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add(
                            Button::new(RichText::new("Done").color(palette.on_accent))
                                .fill(palette.accent)
                                .corner_radius(6)
                                .min_size(vec2(88.0, 32.0)),
                        )
                        .clicked()
                    {
                        open = false;
                    }
                });
            });

        if modal.should_close() {
            open = false;
        }

        self.modals.settings = open;
        self.desktop_notice = if open { desktop_notice } else { None };
        self.file_manager_notice = if open { file_manager_notice } else { None };

        if preference != self.settings.theme {
            self.settings.theme = preference;
            self.apply_theme_preference(ctx);
        }

        if window_controls != self.settings.window_controls {
            self.settings.window_controls = window_controls;
            self.settings.save();
        }

        if ui_scale != self.settings.ui_scale {
            self.settings.ui_scale = ui_scale;
            ctx.set_zoom_factor(ui_scale.factor());
            self.settings.save();
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "egui layout reads as one declarative block; splitting it scatters widget order"
    )]
    fn presets_modal(&mut self, ctx: &egui::Context) {
        if !self.preset_ui.open {
            return;
        }

        let palette = self.palette();
        let presets = self.presets.presets.clone();
        let mut open = true;
        let mut save_name: Option<String> = None;
        let mut delete_name: Option<String> = None;
        let mut load_name: Option<String> = None;

        let modal = egui::Modal::new(egui::Id::unique("presets_modal"))
            .frame(modal_frame(&palette))
            .show(ctx, |ui| {
                ui.set_width(420.0);

                ui.label(
                    RichText::new("Presets")
                        .font(FontId::new(21.0, semibold()))
                        .color(palette.text),
                );
                ui.add_space(4.0);
                ui.label(
                    RichText::new("Saved rule configurations.")
                        .size(12.0)
                        .color(palette.secondary),
                );
                ui.add_space(14.0);

                ui.horizontal(|ui| {
                    if ui.button("Save").clicked() {
                        self.preset_ui.name_open = true;
                        self.preset_ui.name_focus = true;
                        self.preset_name.clear();
                        self.preset_error = None;
                        self.preset_notice = None;
                        self.preset_delete = None;
                    }

                    let has_selection = self.preset_selected.is_some();
                    if ui
                        .add_enabled(has_selection, Button::new("Load"))
                        .on_disabled_hover_text("Select a preset first")
                        .clicked()
                    {
                        load_name.clone_from(&self.preset_selected);
                    }
                    if ui
                        .add_enabled(has_selection, Button::new("Delete"))
                        .on_disabled_hover_text("Select a preset first")
                        .clicked()
                    {
                        self.preset_delete.clone_from(&self.preset_selected);
                    }
                });

                if self.preset_ui.name_open {
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        let enter_pressed = ui.input(|input| input.key_pressed(Key::Enter));
                        let escape_pressed = ui.input(|input| input.key_pressed(Key::Escape));

                        let response = ui.add_sized(
                            [220.0, 28.0],
                            TextEdit::singleline(&mut self.preset_name).hint_text("Preset name"),
                        );
                        if self.preset_ui.name_focus {
                            response.request_focus();
                            self.preset_ui.name_focus = false;
                        }

                        let enter =
                            enter_pressed && (response.has_focus() || response.lost_focus());
                        let escape =
                            escape_pressed && (response.has_focus() || response.lost_focus());

                        if enter || ui.button("Save").clicked() {
                            save_name = Some(self.preset_name.clone());
                        }
                        if escape || ui.button("Cancel").clicked() {
                            self.preset_ui.name_open = false;
                            self.preset_name.clear();
                            self.preset_error = None;
                        }
                    });
                }

                if let Some(name) = self.preset_delete.clone() {
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!("Delete “{name}”?"))
                                .size(12.5)
                                .color(palette.text),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui
                                .add(Button::new(RichText::new("Delete").color(palette.danger)))
                                .clicked()
                            {
                                delete_name = Some(name.clone());
                            }
                            if ui.button("Cancel").clicked() {
                                self.preset_delete = None;
                            }
                        });
                    });
                }

                if let Some(error) = &self.preset_error {
                    ui.add_space(6.0);
                    ui.label(RichText::new(error).size(12.0).color(palette.danger));
                } else if let Some(notice) = &self.preset_notice {
                    ui.add_space(6.0);
                    ui.label(RichText::new(notice).size(12.0).color(palette.secondary));
                }

                ui.add_space(14.0);
                ui.separator();
                ui.add_space(8.0);

                egui::ScrollArea::vertical()
                    .max_height(240.0)
                    .show(ui, |ui| {
                        if presets.is_empty() {
                            ui.add_space(12.0);
                            ui.label(
                                RichText::new(
                                    "No presets yet. Save the current rules to create one.",
                                )
                                .size(12.0)
                                .color(palette.secondary),
                            );
                        } else {
                            for preset in &presets {
                                let selected =
                                    self.preset_selected.as_deref() == Some(preset.name.as_str());
                                let response = preset_row(
                                    ui,
                                    &preset.name,
                                    PresetRowState::from(selected),
                                    &palette,
                                );

                                if response.clicked() {
                                    self.preset_selected = Some(preset.name.clone());
                                    self.preset_delete = None;
                                }
                                if response.double_clicked() {
                                    load_name = Some(preset.name.clone());
                                }
                                ui.add_space(4.0);
                            }
                        }
                    });

                ui.add_space(8.0);
                ui.label(
                    RichText::new("Select a preset and click Load, or double-click it.")
                        .size(12.0)
                        .color(palette.secondary),
                );

                ui.add_space(14.0);
                ui.separator();
                ui.add_space(12.0);

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add(
                            Button::new(RichText::new("Close").color(palette.on_accent))
                                .fill(palette.accent)
                                .corner_radius(6)
                                .min_size(vec2(88.0, 32.0)),
                        )
                        .clicked()
                    {
                        open = false;
                    }
                });
            });

        if modal.should_close() {
            open = false;
        }

        if let Some(name) = save_name {
            self.save_preset(&name);
        }
        if let Some(name) = delete_name {
            self.delete_preset(&name);
        }
        if let Some(name) = load_name {
            self.load_preset(&name);
            open = false;
        }

        self.preset_ui.open = open;
        if !open {
            self.preset_ui.name_open = false;
            self.preset_name.clear();
            self.preset_delete = None;
            self.preset_error = None;
            self.preset_notice = None;
        }
    }

    fn tools_modal(&mut self, ctx: &egui::Context) {
        if !self.tools_open {
            return;
        }

        let palette = self.palette();
        let visible: Vec<Tool> = Tool::ALL
            .iter()
            .copied()
            .filter(|tool| !self.settings.hidden_tools.contains(tool))
            .collect();
        let hidden: Vec<Tool> = Tool::ALL
            .iter()
            .copied()
            .filter(|tool| self.settings.hidden_tools.contains(tool))
            .collect();
        let mut open = true;
        let mut toggled: Option<(Tool, bool)> = None;

        let modal = egui::Modal::new(egui::Id::unique("tools_modal"))
            .frame(modal_frame(&palette))
            .show(ctx, |ui| {
                ui.set_width(560.0);

                ui.label(
                    RichText::new("Tools")
                        .font(FontId::new(21.0, semibold()))
                        .color(palette.text),
                );
                ui.add_space(4.0);
                ui.label(
                    RichText::new("Choose which tools appear in the rule list.")
                        .size(12.0)
                        .color(palette.secondary),
                );
                ui.add_space(14.0);
                ui.separator();
                ui.add_space(8.0);

                egui::ScrollArea::vertical()
                    .max_height(320.0)
                    .show(ui, |ui| {
                        ui.columns(2, |columns| {
                            tools_column(
                                &mut columns[0],
                                &palette,
                                "Visible",
                                &visible,
                                ToolColumn::Visible,
                                &mut toggled,
                            );
                            tools_column(
                                &mut columns[1],
                                &palette,
                                "Hidden",
                                &hidden,
                                ToolColumn::Hidden,
                                &mut toggled,
                            );
                        });
                    });

                ui.add_space(8.0);
                ui.label(
                    RichText::new("Hidden tools are turned off and keep their settings.")
                        .size(12.0)
                        .color(palette.secondary),
                );

                ui.add_space(14.0);
                ui.separator();
                ui.add_space(12.0);

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add(
                            Button::new(RichText::new("Close").color(palette.on_accent))
                                .fill(palette.accent)
                                .corner_radius(6)
                                .min_size(vec2(88.0, 32.0)),
                        )
                        .clicked()
                    {
                        open = false;
                    }
                });
            });

        if modal.should_close() {
            open = false;
        }

        if let Some((tool, show)) = toggled {
            if show {
                self.settings.hidden_tools.remove(&tool);
            } else {
                self.settings.hidden_tools.insert(tool);
                if tool.state(&self.rules) == ToolState::Enabled {
                    tool.set_state(&mut self.rules, ToolState::Disabled);
                    self.preview.dirty = true;
                    self.selection_anchor = None;
                }
            }
            self.settings.save();
        }

        self.tools_open = open;
    }

    fn save_preset(&mut self, raw_name: &str) {
        let name = raw_name.trim();
        if name.is_empty() {
            self.preset_error = Some("Enter a name for the preset.".to_owned());
            return;
        }
        if self.presets.find(name).is_some() {
            self.preset_error = Some("A preset with that name already exists.".to_owned());
            return;
        }

        self.presets.presets.push(crate::presets::Preset {
            name: name.to_owned(),
            rules: self.rules.clone(),
        });

        match self.presets.save() {
            Ok(()) => {
                self.preset_ui.name_open = false;
                self.preset_name.clear();
                self.preset_ui.name_focus = false;
                self.preset_error = None;
                self.preset_notice = Some(format!("Preset “{name}” saved."));
                self.preset_selected = Some(name.to_owned());
            }
            Err(error) => {
                self.presets.presets.pop();
                self.preset_error = Some(error);
            }
        }
    }

    fn delete_preset(&mut self, name: &str) {
        let Some(index) = self.presets.find(name) else {
            return;
        };

        let removed = self.presets.presets.remove(index);
        match self.presets.save() {
            Ok(()) => {
                if self.preset_selected.as_deref() == Some(removed.name.as_str()) {
                    self.preset_selected = None;
                }
                self.preset_delete = None;
                self.preset_error = None;
                self.preset_notice = Some(format!("Preset “{}” deleted.", removed.name));
            }
            Err(error) => {
                self.presets.presets.insert(index, removed);
                self.preset_error = Some(error);
            }
        }
    }

    fn load_preset(&mut self, name: &str) {
        let Some(preset) = self
            .presets
            .presets
            .iter()
            .find(|preset| preset.name == name)
            .cloned()
        else {
            return;
        };

        self.rules = preset.rules;

        if show_tools_used_by(&mut self.settings.hidden_tools, &self.rules) {
            self.settings.save();
        }

        self.preview.dirty = true;
        self.selection_anchor = None;
        self.preset_ui.open = false;
        self.preset_ui.name_open = false;
        self.preset_delete = None;
        self.preset_error = None;
        self.preset_notice = None;
    }

    fn about_modal(&mut self, ctx: &egui::Context) {
        if !self.modals.about {
            return;
        }

        let palette = self.palette();
        let mut open = self.modals.about;

        let modal = egui::Modal::new(egui::Id::unique("about_modal"))
            .frame(modal_frame(&palette))
            .show(ctx, |ui| {
                ui.set_width(400.0);

                ui.label(
                    RichText::new("Rename RX")
                        .font(FontId::new(24.0, semibold()))
                        .color(palette.text),
                );
                ui.add_space(2.0);
                ui.label(
                    RichText::new(format!("Version {}", env!("CARGO_PKG_VERSION")))
                        .size(13.0)
                        .color(palette.secondary),
                );

                ui.add_space(16.0);
                ui.label(
                    RichText::new(
                        "A native batch file renamer for Linux, written in Rust \
                         with egui. Inspired by Rename X for macOS.",
                    )
                    .size(14.0)
                    .color(palette.text),
                );

                ui.add_space(12.0);
                ui.hyperlink_to(
                    "github.com/Alarez777/rename-rx",
                    "https://github.com/Alarez777/rename-rx",
                );

                ui.add_space(16.0);
                ui.label(
                    RichText::new("Built with")
                        .font(FontId::new(12.0, semibold()))
                        .color(palette.secondary),
                );
                ui.add_space(4.0);
                egui::Grid::new("about_versions")
                    .num_columns(2)
                    .spacing(vec2(18.0, 2.0))
                    .show(ui, |ui| {
                        for (name, version) in [
                            ("Rust", env!("RENAME_RX_RUSTC_VERSION")),
                            ("egui", env!("RENAME_RX_EGUI_VERSION")),
                            ("eframe", env!("RENAME_RX_EFRAME_VERSION")),
                            ("egui_extras", env!("RENAME_RX_EGUI_EXTRAS_VERSION")),
                            ("winit", env!("RENAME_RX_WINIT_VERSION")),
                            ("glow", env!("RENAME_RX_GLOW_VERSION")),
                            ("regex", env!("RENAME_RX_REGEX_VERSION")),
                        ] {
                            ui.label(RichText::new(name).size(12.0).color(palette.secondary));
                            ui.label(RichText::new(version).size(12.0).color(palette.text));
                            ui.end_row();
                        }
                    });

                ui.add_space(20.0);
                ui.separator();
                ui.add_space(12.0);

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add(
                            Button::new(RichText::new("Close").color(palette.on_accent))
                                .fill(palette.accent)
                                .corner_radius(6)
                                .min_size(vec2(88.0, 32.0)),
                        )
                        .clicked()
                    {
                        open = false;
                    }
                });
            });

        if modal.should_close() {
            open = false;
        }

        self.modals.about = open;
    }

    #[expect(
        clippy::too_many_lines,
        reason = "egui layout reads as one declarative block; splitting it scatters widget order"
    )]
    fn validation_modal(&mut self, ctx: &egui::Context) {
        if !self.modals.validation {
            return;
        }

        let palette = self.palette();
        let report = &self.preview.report;
        let errors = report.errors();
        let warnings = report.warnings();
        let infos = report.infos();
        let mut open = self.modals.validation;
        let mut selected: Option<FileId> = None;

        let modal = egui::Modal::new(egui::Id::unique("validation_modal"))
            .frame(modal_frame(&palette))
            .show(ctx, |ui| {
                ui.set_width(600.0);

                ui.label(
                    RichText::new("Validity")
                        .font(FontId::new(21.0, semibold()))
                        .color(palette.text),
                );
                ui.add_space(4.0);

                let summary = if report.issues.is_empty() {
                    "No issues found".to_owned()
                } else {
                    format!(
                        "{errors} {} · {warnings} {} · {infos} info",
                        plural(errors, "error", "errors"),
                        plural(warnings, "warning", "warnings")
                    )
                };
                let summary_color = if errors > 0 {
                    palette.danger
                } else if warnings > 0 {
                    palette.warning
                } else {
                    palette.secondary
                };
                ui.label(RichText::new(summary).size(13.0).color(summary_color));

                if report.issues.is_empty() {
                    ui.add_space(24.0);
                    ui.label(
                        RichText::new("Everything looks good.")
                            .size(14.0)
                            .color(palette.secondary),
                    );
                    ui.add_space(24.0);
                } else {
                    ui.add_space(12.0);

                    egui::ScrollArea::vertical()
                        .max_height(330.0)
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());

                            for issue in &report.issues {
                                ui.horizontal(|ui| {
                                    paint_severity_dot(ui, issue.severity, &palette);

                                    if let Some(file_id) = issue.file_id {
                                        if let Some(file) =
                                            self.files.iter().find(|file| file.id == file_id)
                                        {
                                            let response = ui.add(
                                                egui::Label::new(
                                                    RichText::new(&file.original_name)
                                                        .color(palette.accent),
                                                )
                                                .sense(Sense::click()),
                                            );
                                            if response.clicked() {
                                                selected = Some(file_id);
                                            }
                                        }
                                    } else {
                                        ui.label(
                                            RichText::new("Rule")
                                                .size(12.0)
                                                .color(palette.secondary),
                                        );
                                    }

                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(&issue.message).color(palette.text),
                                        )
                                        .wrap(),
                                    );
                                });
                                ui.add_space(2.0);
                            }
                        });

                    ui.add_space(8.0);
                    ui.label(
                        RichText::new(
                            "Errors block renaming. Warnings can be reviewed and accepted.",
                        )
                        .size(12.0)
                        .color(palette.secondary),
                    );
                }

                ui.add_space(16.0);
                ui.separator();
                ui.add_space(12.0);

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add(
                            Button::new(RichText::new("Close").color(palette.on_accent))
                                .fill(palette.accent)
                                .corner_radius(6)
                                .min_size(vec2(88.0, 32.0)),
                        )
                        .clicked()
                    {
                        open = false;
                    }
                });
            });

        if modal.should_close() {
            open = false;
        }

        if let Some(file_id) = selected {
            self.select_file_by_id(file_id);
            open = false;
        }

        self.modals.validation = open;
    }

    #[expect(
        clippy::too_many_lines,
        reason = "egui layout reads as one declarative block; splitting it scatters widget order"
    )]
    fn rule_settings_modal(&mut self, ctx: &egui::Context) {
        let Some(target) = self.rule_settings else {
            return;
        };
        let kind = target.kind;
        let palette = self.palette();

        let Some(rule) = self.rules.rules_mut().get_mut(target.index) else {
            self.rule_settings = None;
            return;
        };
        if !rule_has_settings(rule, kind) {
            self.rule_settings = None;
            return;
        }
        let mut open = true;
        let mut changed = false;

        let modal = egui::Modal::new(egui::Id::unique("rule_settings_modal"))
            .frame(modal_frame(&palette))
            .show(ctx, |ui| {
                ui.set_width(420.0);

                ui.label(
                    RichText::new(kind.title())
                        .font(FontId::new(20.0, semibold()))
                        .color(palette.text),
                );
                ui.add_space(6.0);

                let description = match kind {
                    RuleSettings::Replace => "These options apply to the Find and Replace fields.",
                    RuleSettings::Regex => "These options apply to the regular expression.",
                    RuleSettings::Serialize => {
                        "Step, padding and the text around the number. \
                         Start, After/Before and offset stay in the rule row."
                    }
                };
                ui.label(
                    RichText::new(description)
                        .size(12.5)
                        .color(palette.secondary),
                );

                ui.add_space(14.0);

                ui.scope(|ui| {
                    style_controls(ui, &palette);

                    match (kind, rule) {
                        (RuleSettings::Replace, Rule::Replace(rule)) => {
                            changed |= ui
                                .checkbox(&mut rule.case_sensitive, "Case sensitive")
                                .changed();
                            changed |= ui.checkbox(&mut rule.whole_word, "Whole word").changed();
                        }
                        (RuleSettings::Regex, Rule::Regex(rule)) => {
                            changed |= ui
                                .checkbox(&mut rule.case_insensitive, "Ignore case")
                                .changed();
                        }
                        (RuleSettings::Serialize, Rule::Serialize(rule)) => {
                            changed |= labeled_spinbox_u32(
                                ui,
                                "Step",
                                &mut rule.step,
                                1..=999,
                                SPINBOX_WIDTH,
                            );
                            ui.add_space(6.0);
                            changed |= ui
                                .checkbox(&mut rule.auto_padding, "Automatic padding")
                                .changed();
                            ui.add_space(6.0);
                            changed |= ui
                                .add_enabled_ui(!rule.auto_padding, |ui| {
                                    labeled_spinbox_u32(
                                        ui,
                                        "Width",
                                        &mut rule.padding,
                                        1..=12,
                                        SPINBOX_WIDTH,
                                    )
                                })
                                .inner;
                            ui.add_space(6.0);
                            changed |= ui
                                .add_enabled_ui(rule.auto_padding, |ui| {
                                    labeled_spinbox_u32(
                                        ui,
                                        "Min width",
                                        &mut rule.min_padding,
                                        1..=12,
                                        SPINBOX_WIDTH,
                                    )
                                })
                                .inner;

                            ui.add_space(12.0);
                            ui.label(RichText::new("Prefix").size(12.5).color(palette.secondary));
                            changed |= text_edit_fill(ui, &mut rule.prefix, "Prefix");

                            ui.add_space(8.0);
                            ui.label(RichText::new("Suffix").size(12.5).color(palette.secondary));
                            changed |= text_edit_fill(ui, &mut rule.suffix, "Suffix");

                            ui.add_space(6.0);
                            let hint = if rule.auto_padding {
                                "Automatic padding fits the widest number in the batch and \
                                 never goes below the minimum (5 files with 2 → 01 … 05). \
                                 The width above is kept for manual mode."
                            } else {
                                "Padding is the total width of the number (2 → 01). \
                                 The default prefix is a space."
                            };
                            ui.label(RichText::new(hint).size(12.0).color(palette.secondary));
                        }
                        _ => {}
                    }
                });

                ui.add_space(20.0);
                ui.separator();
                ui.add_space(12.0);

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add(
                            Button::new(RichText::new("Done").color(palette.on_accent))
                                .fill(palette.accent)
                                .corner_radius(6)
                                .min_size(vec2(88.0, 32.0)),
                        )
                        .clicked()
                    {
                        open = false;
                    }
                });
            });

        if modal.should_close() {
            open = false;
        }

        if !open {
            self.rule_settings = None;
        }

        if changed {
            if let Some(rule) = self.rules.rules_mut().get_mut(target.index) {
                rule.enable();
            }
            self.preview.dirty = true;
            ctx.request_repaint();
        }
    }

    fn confirm_rename_modal(&mut self, ctx: &egui::Context) {
        if !self.confirm_rename_open {
            return;
        }

        let palette = self.palette();
        let warnings = self.preview.report.warnings();
        let mut open = self.confirm_rename_open;
        let mut confirmed = false;
        let mut review = false;

        let modal = egui::Modal::new(egui::Id::unique("confirm_rename_modal"))
            .frame(modal_frame(&palette))
            .show(ctx, |ui| {
                ui.set_width(460.0);

                ui.label(
                    RichText::new("Rename files?")
                        .font(FontId::new(21.0, semibold()))
                        .color(palette.text),
                );
                ui.add_space(8.0);
                ui.label(
                    RichText::new(format!(
                        "Validity found {warnings} {} and no errors.",
                        plural(warnings, "warning", "warnings")
                    ))
                    .size(14.0)
                    .color(palette.warning),
                );
                ui.add_space(8.0);
                ui.label(
                    RichText::new(
                        "The names will be applied directly to the files on disk. \
                         You can undo this operation once afterwards.",
                    )
                    .size(13.0)
                    .color(palette.secondary),
                );

                ui.add_space(20.0);
                ui.separator();
                ui.add_space(12.0);

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add(
                            Button::new(RichText::new("Rename Anyway").color(palette.on_accent))
                                .fill(palette.accent)
                                .corner_radius(6)
                                .min_size(vec2(130.0, 32.0)),
                        )
                        .clicked()
                    {
                        confirmed = true;
                        open = false;
                    }

                    if ui.button("Cancel").clicked() {
                        open = false;
                    }

                    if ui.button("Review Warnings").clicked() {
                        review = true;
                        open = false;
                    }
                });
            });

        if modal.should_close() {
            open = false;
        }

        self.confirm_rename_open = open;

        if review {
            self.modals.validation = true;
        }

        if confirmed {
            self.perform_rename();
        }
    }

    fn rename_error_modal(&mut self, ctx: &egui::Context) {
        let Some(message) = self.rename_error.clone() else {
            return;
        };

        let palette = self.palette();
        let mut open = true;

        let modal = egui::Modal::new(egui::Id::unique("rename_error_modal"))
            .frame(modal_frame(&palette))
            .show(ctx, |ui| {
                ui.set_width(540.0);

                ui.label(
                    RichText::new("Operation failed")
                        .font(FontId::new(21.0, semibold()))
                        .color(palette.danger),
                );
                ui.add_space(10.0);
                ui.add(
                    egui::Label::new(RichText::new(&message).size(13.5).color(palette.text)).wrap(),
                );
                ui.add_space(16.0);
                ui.separator();
                ui.add_space(12.0);

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add(
                            Button::new(RichText::new("Close").color(palette.on_accent))
                                .fill(palette.accent)
                                .corner_radius(6)
                                .min_size(vec2(88.0, 32.0)),
                        )
                        .clicked()
                    {
                        open = false;
                    }
                });
            });

        if modal.should_close() {
            open = false;
        }

        if !open {
            self.rename_error = None;
        }
    }

    fn rename_summary_modal(&mut self, ctx: &egui::Context) {
        let Some(summary) = &self.rename_summary else {
            return;
        };

        let palette = self.palette();
        let headline = summary.headline();
        let warning = summary.reload_warning();
        let mut open = true;
        let mut undo = false;

        let modal = egui::Modal::new(egui::Id::unique("rename_summary_modal"))
            .frame(modal_frame(&palette))
            .show(ctx, |ui| {
                ui.set_width(440.0);

                ui.label(
                    RichText::new("Files renamed")
                        .font(FontId::new(21.0, semibold()))
                        .color(palette.text),
                );
                ui.add_space(10.0);
                ui.label(RichText::new(headline).size(13.5).color(palette.text));

                if let Some(warning) = warning {
                    ui.add_space(8.0);
                    ui.label(RichText::new(warning).size(13.0).color(palette.warning));
                }

                ui.add_space(16.0);
                ui.separator();
                ui.add_space(12.0);

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add(
                            Button::new(RichText::new("Close").color(palette.on_accent))
                                .fill(palette.accent)
                                .corner_radius(6)
                                .min_size(vec2(88.0, 32.0)),
                        )
                        .clicked()
                    {
                        open = false;
                    }

                    if ui.button("Undo Rename").clicked() {
                        undo = true;
                        open = false;
                    }
                });
            });

        if modal.should_close() {
            open = false;
        }

        if !open {
            self.rename_summary = None;
        }

        if undo {
            self.undo_last_rename();
        }
    }

    fn drag_overlay(&self, ctx: &egui::Context) {
        let hovering = ctx.input(|input| !input.raw.hovered_files.is_empty());
        if !hovering {
            return;
        }

        let palette = self.palette();
        let rect = ctx.content_rect().shrink(10.0);
        let painter = ctx.layer_painter(LayerId::new(
            Order::Foreground,
            egui::Id::unique("drop_overlay"),
        ));

        painter.rect_filled(rect, CornerRadius::same(12), Color32::from_black_alpha(150));
        painter.rect_stroke(
            rect,
            CornerRadius::same(12),
            Stroke::new(2.0, palette.accent),
            StrokeKind::Inside,
        );
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            "Drop files to add them",
            FontId::new(20.0, semibold()),
            Color32::WHITE,
        );
    }
}

impl eframe::App for RenameRxApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        // Transparent corners let the custom headerbar and footer look rounded.
        [0.0, 0.0, 0.0, 0.0]
    }

    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();

        self.sync_ui_scale(&ctx);
        self.poll_system_theme(&ctx);
        self.poll_incoming(&ctx);
        if self.settings.window_controls.resolved() == WindowControlsStyle::Adwaita {
            handle_window_resize(&ctx);
        }
        self.handle_shortcuts(&ctx);
        self.handle_dropped_files(&ctx);

        if self.preview.dirty {
            self.recompute_preview();
        }

        self.header(ui);

        if self.preview.dirty {
            self.recompute_preview();
        }

        self.footer(ui);

        let rules_changed = self.rules_panel(ui);
        if rules_changed {
            self.preview.dirty = true;
            self.selection_anchor = None;
        }
        if self.preview.dirty {
            self.recompute_preview();
        }

        self.central(ui);

        self.validation_modal(&ctx);
        self.rule_settings_modal(&ctx);
        self.confirm_rename_modal(&ctx);
        self.rename_error_modal(&ctx);
        self.rename_summary_modal(&ctx);
        self.settings_modal(&ctx);
        self.presets_modal(&ctx);
        self.tools_modal(&ctx);
        self.about_modal(&ctx);
        self.incoming_modal(&ctx, frame);
        self.poll_pending_window(&ctx, frame);
        self.drag_overlay(&ctx);

        if self.requests.rename {
            self.requests.rename = false;
            self.handle_rename_request();
            ctx.request_repaint();
        }

        if self.requests.add_files {
            self.requests.add_files = false;
            self.pick_files();
            ctx.request_repaint();
        }
    }
}

fn add_status(added: usize, duplicates: usize, folders: usize, failed: usize) -> String {
    let mut parts = Vec::new();

    if added > 0 {
        parts.push(format!("{added} {} added", plural(added, "file", "files")));
    }
    if duplicates > 0 {
        parts.push(format!(
            "{duplicates} {} skipped",
            plural(duplicates, "duplicate", "duplicates")
        ));
    }
    if folders > 0 {
        parts.push(format!(
            "{folders} {} ignored",
            plural(folders, "folder", "folders")
        ));
    }
    if failed > 0 {
        parts.push(format!("{failed} could not be read"));
    }

    if parts.is_empty() {
        "No files added".to_owned()
    } else {
        parts.join(" · ")
    }
}

fn plural<'a>(count: usize, singular: &'a str, plural: &'a str) -> &'a str {
    if count == 1 { singular } else { plural }
}

fn format_date(time: Option<SystemTime>) -> String {
    time.map_or_else(
        || "—".to_owned(),
        |time| {
            let datetime: DateTime<Local> = time.into();
            datetime.format("%d/%m/%Y").to_string()
        },
    )
}

fn original_column_max_width(table_width: f32, spacing: f32) -> f32 {
    // Five columns leave four gaps. Reserve the maximum width of every other
    // resizable column so any combination of widths leaves Preview usable.
    (table_width
        - INDEX_COLUMN_MAX_WIDTH
        - TYPE_COLUMN_MAX_WIDTH
        - CREATED_COLUMN_MAX_WIDTH
        - PREVIEW_MIN_WIDTH
        - spacing * 4.0)
        .max(ORIGINAL_COLUMN_MIN_WIDTH)
}

/// Dragging the Preview/Created separator right grows Preview and shrinks
/// Created; the two columns split the same available space.
fn resized_created_width(current: f32, drag_delta_x: f32) -> f32 {
    (current - drag_delta_x).clamp(CREATED_COLUMN_MIN_WIDTH, CREATED_COLUMN_MAX_WIDTH)
}

/// True when the pointer is close enough to a column boundary that the click
/// belongs to the resize handle rather than to the row underneath.
fn pointer_on_column_separator(ui: &Ui, header_rects: &[Rect], spacing: f32) -> bool {
    let Some(pointer) = ui.input(|input| input.pointer.latest_pos()) else {
        return false;
    };
    let grab = ui
        .style()
        .interaction
        .resize_grab_radius_side
        .max(COLUMN_RESIZE_GRAB_WIDTH * 0.5);

    header_rects.iter().take(4).any(|rect| {
        let boundary = rect.right() + spacing * 0.5;
        (pointer.x - boundary).abs() <= grab
    })
}

/// Winit selects Wayland when either of these variables is present.
pub(crate) fn is_wayland_session() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some_and(|value| !value.is_empty())
        || std::env::var_os("WAYLAND_SOCKET").is_some_and(|value| !value.is_empty())
}

/// Build the command for a secondary window, forwarding a focus token.
fn new_instance_command(
    launcher: PathBuf,
    paths: &[PathBuf],
    activation_token: Option<&str>,
) -> std::process::Command {
    let mut command = std::process::Command::new(launcher);
    command.arg("--new-instance");
    command.arg("--");
    command.args(paths);
    command.env_remove("XDG_ACTIVATION_TOKEN");
    command.env_remove("DESKTOP_STARTUP_ID");
    if let Some(token) = activation_token {
        command.env("XDG_ACTIVATION_TOKEN", token);
        command.env("DESKTOP_STARTUP_ID", token);
    }
    command
}

fn file_table_header(mut header: TableRow<'_, '_>, context: &FileTableContext<'_>) -> [Rect; 5] {
    let mut index_rect = Rect::NOTHING;
    header.col(|ui| {
        index_rect = ui.max_rect();
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            header_label(ui, "#", context.palette);
        });
    });

    let mut original_rect = Rect::NOTHING;
    header.col(|ui| {
        original_rect = ui.max_rect();
        header_label(ui, "Original File Name", context.palette);
    });

    let mut type_rect = Rect::NOTHING;
    header.col(|ui| {
        type_rect = ui.max_rect();
        header_label(ui, "Type", context.palette);
    });

    let mut preview_rect = Rect::NOTHING;
    header.col(|ui| {
        preview_rect = ui.max_rect();
        header_label(ui, "Preview File Name", context.palette);
    });

    let mut created_rect = Rect::NOTHING;
    header.col(|ui| {
        created_rect = ui.max_rect();
        header_label(ui, "Created", context.palette);
    });

    [
        index_rect,
        original_rect,
        type_rect,
        preview_rect,
        created_rect,
    ]
}

fn file_table_row(
    mut row: TableRow<'_, '_>,
    context: &FileTableContext<'_>,
) -> Option<(FileId, usize)> {
    let display_index = row.index();
    let &file_index = context.order.get(display_index)?;
    let file = context.files.get(file_index)?;
    let preview = context
        .previews
        .get(file_index)
        .map_or(file.original_name.as_str(), String::as_str);

    row.set_selected(context.selected.contains(&file.id));

    row.col(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.label(
                RichText::new((display_index + 1).to_string())
                    .size(12.0)
                    .color(context.palette.secondary),
            );
        });
    });

    row.col(|ui| {
        ui.add(
            egui::Label::new(RichText::new(&file.original_name).color(context.palette.text))
                .truncate()
                .selectable(false),
        );
    });

    row.col(|ui| {
        paint_type_cell(ui, file.extension(), context.palette);
    });

    row.col(|ui| {
        ui.add(
            egui::Label::new(RichText::new(preview).color(context.palette.secondary))
                .truncate()
                .selectable(false),
        );
    });

    row.col(|ui| {
        ui.label(
            RichText::new(format_date(file.display_time()))
                .size(12.5)
                .color(context.palette.secondary),
        );
    });

    let response = row.response();
    let clicked = response.clicked().then_some((file.id, display_index));
    response.on_hover_text(file.path.display().to_string());
    clicked
}

fn header_font() -> FontId {
    FontId::new(HEADER_FONT_SIZE, semibold())
}

fn header_label(ui: &mut Ui, text: &str, palette: &Palette) {
    ui.label(
        RichText::new(text)
            .font(header_font())
            .color(palette.secondary),
    );
}

struct RulePanelContext<'a> {
    palette: &'a Palette,
    columns: RuleColumns,
    open_settings: &'a mut Option<RuleSettingsTarget>,
    actions: RuleRowActions,
}

fn rule_rows(
    ui: &mut Ui,
    palette: &Palette,
    columns: RuleColumns,
    rules: &mut RuleSet,
    open_settings: &mut Option<RuleSettingsTarget>,
    hidden: &BTreeSet<Tool>,
) -> bool {
    let mut changed = false;
    let removables = removable_rules(rules);

    let request = {
        let mut context = RulePanelContext {
            palette,
            columns,
            open_settings,
            actions: RuleRowActions::default(),
        };

        for (index, rule) in rules.rules_mut().iter_mut().enumerate() {
            let tool = tool_for_kind(rule.kind());
            if hidden.contains(&tool) {
                continue;
            }

            let action = if tool.can_duplicate() {
                if removables[index] {
                    Some(RuleActionIcon::Remove)
                } else {
                    Some(RuleActionIcon::Add)
                }
            } else {
                None
            };
            let meta = RuleRowMeta { index, action };

            changed |= match rule {
                Rule::NewName(rule) => new_name_row(ui, &mut context, meta, rule),
                Rule::Replace(rule) => replace_row(ui, &mut context, meta, rule),
                Rule::Regex(rule) => regex_row(ui, &mut context, meta, rule),
                Rule::Insert(rule) => insert_row(ui, &mut context, meta, rule),
                Rule::Keep(rule) => keep_row(ui, &mut context, meta, rule),
                Rule::Remove(rule) => remove_rule_row(ui, &mut context, meta, rule),
                Rule::Move(rule) => move_row(ui, &mut context, meta, rule),
                Rule::Serialize(rule) => serialize_row(ui, &mut context, meta, rule),
                Rule::Prefix(rule) => text_row(ui, &mut context, meta, "Prefix", rule),
                Rule::Suffix(rule) => text_row(ui, &mut context, meta, "Suffix", rule),
                Rule::Extension(rule) => extension_row(ui, &mut context, meta, rule),
                Rule::Case(rule) => case_row(ui, &mut context, meta, rule),
            };
        }

        if !hidden.contains(&Tool::Sort) {
            let meta = RuleRowMeta {
                index: rules.rules().len(),
                action: None,
            };
            changed |= sort_row(ui, &mut context, meta, rules.sort_mut());
        }

        context.actions.request
    };

    if let Some(request) = request {
        match request.action {
            RuleActionIcon::Add => {
                changed = add_duplicate_rule(rules, request.index).is_some();
            }
            RuleActionIcon::Remove => {
                if rules.remove(request.index).is_some() {
                    changed = true;
                }
            }
        }
    }

    changed
}

fn removable_rules(rules: &RuleSet) -> Vec<bool> {
    let mut seen = BTreeSet::new();

    rules
        .rules()
        .iter()
        .map(|rule| !seen.insert(rule.kind()))
        .collect()
}

/// Adds an enabled duplicate of the rule at `index` after its existing kind.
///
/// Pressing `+` means the rule type is wanted, so the source row is enabled
/// too. Returns the inserted index, or `None` if `index` is out of range.
fn add_duplicate_rule(rules: &mut RuleSet, index: usize) -> Option<usize> {
    let kind = {
        let source = rules.rules_mut().get_mut(index)?;
        source.enable();
        source.kind()
    };

    let mut rule = Rule::default_for(kind);
    rule.enable();
    let insert_at = duplicate_insert_index(rules.rules(), index);
    rules.insert(insert_at, rule);
    Some(insert_at)
}

/// Returns where to insert a duplicate of the rule at `index`.
///
/// Duplicates of a rule kind stay in order: each new one goes after the last
/// rule of that kind, so repeated `+` presses append instead of reversing.
fn duplicate_insert_index(rules: &[Rule], index: usize) -> usize {
    let Some(kind) = rules.get(index).map(Rule::kind) else {
        return index.saturating_add(1);
    };

    rules
        .iter()
        .rposition(|rule| rule.kind() == kind)
        .map_or(rules.len(), |last| last + 1)
}

fn tool_for_kind(kind: RuleKind) -> Tool {
    match kind {
        RuleKind::NewName => Tool::NewName,
        RuleKind::Replace => Tool::Replace,
        RuleKind::Regex => Tool::Regex,
        RuleKind::Insert => Tool::Insert,
        RuleKind::Keep => Tool::Keep,
        RuleKind::Remove => Tool::Remove,
        RuleKind::Move => Tool::Move,
        RuleKind::Serialize => Tool::Serialize,
        RuleKind::Prefix => Tool::Prefix,
        RuleKind::Suffix => Tool::Suffix,
        RuleKind::Extension => Tool::Extension,
        RuleKind::Case => Tool::Case,
    }
}

fn new_name_row(
    ui: &mut Ui,
    context: &mut RulePanelContext<'_>,
    meta: RuleRowMeta,
    rule: &mut NewNameRule,
) -> bool {
    let NewNameRule { enabled, value } = rule;
    RuleRow::new("New Name", enabled, None, context, meta)
        .show(ui, |ui| text_edit_fill(ui, value, "New base name"))
}

fn replace_row(
    ui: &mut Ui,
    context: &mut RulePanelContext<'_>,
    meta: RuleRowMeta,
    rule: &mut ReplaceRule,
) -> bool {
    let ReplaceRule {
        enabled,
        find,
        replace,
        case_sensitive: _,
        whole_word: _,
    } = rule;
    RuleRow::new(
        "Replace",
        enabled,
        Some(RuleSettings::Replace),
        context,
        meta,
    )
    .show(ui, |ui| {
        two_text_fields(ui, find, "Find", replace, "Replace")
    })
}

fn regex_row(
    ui: &mut Ui,
    context: &mut RulePanelContext<'_>,
    meta: RuleRowMeta,
    rule: &mut RegexRule,
) -> bool {
    let RegexRule {
        enabled,
        pattern,
        replacement,
        case_insensitive: _,
    } = rule;
    RuleRow::new(
        "Regular Expression",
        enabled,
        Some(RuleSettings::Regex),
        context,
        meta,
    )
    .show(ui, |ui| {
        two_text_fields(ui, pattern, "Pattern", replacement, "Replacement")
    })
}

fn insert_row(
    ui: &mut Ui,
    context: &mut RulePanelContext<'_>,
    meta: RuleRowMeta,
    rule: &mut InsertRule,
) -> bool {
    let InsertRule {
        enabled,
        text,
        position,
        anchor,
    } = rule;
    RuleRow::new("Insert", enabled, None, context, meta).show(ui, |ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let mut row_changed = spinbox_u32(ui, position, 0..=999, SPINBOX_WIDTH);
            row_changed |= combo_insert_anchor(ui, anchor);
            let text_width = ui.available_width().max(80.0);
            row_changed |= text_edit_width(ui, text, text_width, "Text to insert");
            row_changed
        })
        .inner
    })
}

fn keep_row(
    ui: &mut Ui,
    context: &mut RulePanelContext<'_>,
    meta: RuleRowMeta,
    rule: &mut KeepRule,
) -> bool {
    let KeepRule {
        enabled,
        count,
        origin,
        position,
    } = rule;
    RuleRow::new("Keep", enabled, None, context, meta).show(ui, |ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let mut row_changed = spinbox_u32(ui, position, 0..=999, SPINBOX_WIDTH);
            row_changed |= combo_character_origin(ui, "keep_origin", origin);
            row_changed |= rtl_labeled_spinbox_u32(ui, "Characters", count, 1..=999, SPINBOX_WIDTH);
            row_changed
        })
        .inner
    })
}

fn remove_rule_row(
    ui: &mut Ui,
    context: &mut RulePanelContext<'_>,
    meta: RuleRowMeta,
    rule: &mut RemoveRule,
) -> bool {
    let RemoveRule {
        enabled,
        count,
        origin,
        position,
    } = rule;
    RuleRow::new("Remove", enabled, None, context, meta).show(ui, |ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let mut row_changed = spinbox_u32(ui, position, 0..=999, SPINBOX_WIDTH);
            row_changed |= combo_character_origin(ui, "remove_origin", origin);
            row_changed |= rtl_labeled_spinbox_u32(ui, "Characters", count, 1..=999, SPINBOX_WIDTH);
            row_changed
        })
        .inner
    })
}

fn move_row(
    ui: &mut Ui,
    context: &mut RulePanelContext<'_>,
    meta: RuleRowMeta,
    rule: &mut MoveRule,
) -> bool {
    let MoveRule {
        enabled,
        start,
        length,
        anchor,
        destination,
        offset,
    } = rule;
    RuleRow::new("Move", enabled, None, context, meta).show(ui, |ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let mut row_changed = spinbox_u32(ui, offset, 0..=999, SPINBOX_WIDTH);
            row_changed |= combo_character_origin(ui, "move_destination", destination);
            row_changed |= rtl_labeled_spinbox_u32(ui, "Length", length, 1..=999, SPINBOX_WIDTH);
            row_changed |= spinbox_u32(ui, start, 0..=999, SPINBOX_WIDTH);
            row_changed |= combo_move_anchor(ui, "move_anchor", anchor);
            row_changed
        })
        .inner
    })
}

fn serialize_row(
    ui: &mut Ui,
    context: &mut RulePanelContext<'_>,
    meta: RuleRowMeta,
    rule: &mut SerializeRule,
) -> bool {
    // `SerializeRule` is non-exhaustive, so borrow the fields the row edits
    // separately from the enable checkbox.
    let start = &mut rule.start;
    let offset = &mut rule.offset;
    let position = &mut rule.position;
    let prefix = &mut rule.prefix;
    let suffix = &mut rule.suffix;
    RuleRow::new(
        "Serialize",
        &mut rule.enabled,
        Some(RuleSettings::Serialize),
        context,
        meta,
    )
    .show(ui, |ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let mut row_changed = spinbox_u32(ui, offset, 0..=999_999, SPINBOX_WIDTH);
            row_changed |= combo_serialize_position(ui, position, prefix, suffix);
            row_changed |= rtl_labeled_spinbox_u32(ui, "Start", start, 0..=999_999, SPINBOX_WIDTH);
            row_changed
        })
        .inner
    })
}

fn text_row(
    ui: &mut Ui,
    context: &mut RulePanelContext<'_>,
    meta: RuleRowMeta,
    name: &str,
    rule: &mut TextRule,
) -> bool {
    let TextRule { enabled, text } = rule;
    RuleRow::new(name, enabled, None, context, meta).show(ui, |ui| text_edit_fill(ui, text, name))
}

fn extension_row(
    ui: &mut Ui,
    context: &mut RulePanelContext<'_>,
    meta: RuleRowMeta,
    rule: &mut ExtensionRule,
) -> bool {
    let ExtensionRule { enabled, value } = rule;
    RuleRow::new("Extension", enabled, None, context, meta)
        .show(ui, |ui| text_edit_fill(ui, value, "e.g. jpg"))
}

fn case_row(
    ui: &mut Ui,
    context: &mut RulePanelContext<'_>,
    meta: RuleRowMeta,
    rule: &mut CaseRule,
) -> bool {
    let CaseRule { enabled, mode } = rule;
    RuleRow::new("Case", enabled, None, context, meta).show(ui, |ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            combo_case_mode(ui, mode)
        })
        .inner
    })
}

fn sort_row(
    ui: &mut Ui,
    context: &mut RulePanelContext<'_>,
    meta: RuleRowMeta,
    rule: &mut SortRule,
) -> bool {
    let SortRule {
        enabled,
        method,
        descending,
    } = rule;
    RuleRow::new("Sort", enabled, None, context, meta).show(ui, |ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let mut row_changed = ui.checkbox(descending, "Descending").changed();
            row_changed |= combo_sort_method(ui, method);
            row_changed
        })
        .inner
    })
}

/// One row in the rule panel.
struct RuleRow<'a, 'context> {
    name: &'a str,
    enabled: &'a mut bool,
    settings: Option<RuleSettings>,
    context: &'a mut RulePanelContext<'context>,
    meta: RuleRowMeta,
}

impl<'a, 'context> RuleRow<'a, 'context> {
    fn new(
        name: &'a str,
        enabled: &'a mut bool,
        settings: Option<RuleSettings>,
        context: &'a mut RulePanelContext<'context>,
        meta: RuleRowMeta,
    ) -> Self {
        Self {
            name,
            enabled,
            settings,
            context,
            meta,
        }
    }

    fn show(self, ui: &mut Ui, controls: impl FnOnce(&mut Ui) -> bool) -> bool {
        let Self {
            name,
            enabled,
            settings,
            context,
            meta,
        } = self;
        let palette = context.palette;
        let columns = context.columns;
        let mut changed = false;
        // Edits in a rule's own controls turn it on; the enable checkbox and
        // the name label stay pure toggles.
        let mut controls_changed = false;

        // Sibling row UIs share the same scope id, so fixed combo-box salts
        // would collide across duplicate rows. Scope each row by its index.
        ui.push_id(("rule_row", meta.index), |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = columns.gap;

                ui.allocate_ui_with_layout(
                    vec2(columns.actions, RULE_ROW_HEIGHT),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.set_width(columns.actions);

                        if let Some(action) = meta.action
                            && rule_action_button(ui, palette, action)
                        {
                            context.actions.request = Some(RuleRowRequest {
                                index: meta.index,
                                action,
                            });
                        }
                    },
                );

                ui.allocate_ui_with_layout(
                    vec2(columns.name, RULE_ROW_HEIGHT),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.set_width(columns.name);

                        changed |= ui
                            .checkbox(enabled, "")
                            .on_hover_text("Apply this rule")
                            .changed();

                        let text = if *enabled {
                            RichText::new(name)
                                .size(13.5)
                                .color(palette.text)
                                .font(FontId::new(13.5, semibold()))
                        } else {
                            RichText::new(name).size(13.5).color(palette.secondary)
                        };
                        let response = ui
                            .add(
                                egui::Label::new(text)
                                    .truncate()
                                    .selectable(false)
                                    .sense(Sense::click()),
                            )
                            .on_hover_cursor(CursorIcon::PointingHand)
                            .on_hover_text("Double-click to enable or disable");
                        if response.double_clicked() {
                            *enabled = !*enabled;
                            changed = true;
                        }
                    },
                );

                ui.allocate_ui_with_layout(
                    vec2(columns.controls, RULE_ROW_HEIGHT),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.set_width(columns.controls);
                        controls_changed = controls(ui);
                    },
                );

                ui.allocate_ui_with_layout(
                    vec2(columns.settings, RULE_ROW_HEIGHT),
                    Layout::right_to_left(Align::Center),
                    |ui| {
                        ui.set_width(columns.settings);

                        if let Some(kind) = settings
                            && settings_button(ui, palette, kind)
                        {
                            *context.open_settings = Some(RuleSettingsTarget {
                                index: meta.index,
                                kind,
                            });
                        }
                    },
                );
            });
        });

        if controls_changed {
            *enabled = true;
            changed = true;
        }

        changed
    }
}

fn rule_action_button(ui: &mut Ui, palette: &Palette, icon: RuleActionIcon) -> bool {
    let (rect, response) =
        ui.allocate_exact_size(vec2(RULE_ACTION_SIZE, RULE_ACTION_SIZE), Sense::click());

    if response.hovered() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(5), palette.button_hover);
    } else if response.is_pointer_button_down_on() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(5), palette.button_active);
    }

    let hover_color = match icon {
        RuleActionIcon::Add => palette.accent,
        RuleActionIcon::Remove => palette.danger,
    };
    let color = if response.hovered() {
        hover_color
    } else {
        palette.secondary
    };
    let center = rect.center();
    let half = 4.5;
    let stroke = Stroke::new(1.6, color);
    ui.painter().line_segment(
        [
            pos2(center.x - half, center.y),
            pos2(center.x + half, center.y),
        ],
        stroke,
    );
    if matches!(icon, RuleActionIcon::Add) {
        ui.painter().line_segment(
            [
                pos2(center.x, center.y - half),
                pos2(center.x, center.y + half),
            ],
            stroke,
        );
    }

    let clicked = response.clicked();
    response.on_hover_text(match icon {
        RuleActionIcon::Add => "Add another rule",
        RuleActionIcon::Remove => "Remove this rule",
    });
    clicked
}

fn text_edit_fill(ui: &mut Ui, value: &mut String, hint: &str) -> bool {
    let width = ui.available_width().max(60.0);
    text_edit_width(ui, value, width, hint)
}

fn text_edit_width(ui: &mut Ui, value: &mut String, width: f32, hint: &str) -> bool {
    ui.add_sized(
        vec2(width, 28.0),
        TextEdit::singleline(value).hint_text(hint.to_owned()),
    )
    .changed()
}

fn two_text_fields(
    ui: &mut Ui,
    first: &mut String,
    first_hint: &str,
    second: &mut String,
    second_hint: &str,
) -> bool {
    let gap = ui.spacing().item_spacing.x;
    let width = ((ui.available_width() - gap) / 2.0).max(60.0);

    let mut changed = text_edit_width(ui, first, width, first_hint);
    changed |= text_edit_width(ui, second, width, second_hint);
    changed
}

fn labeled_spinbox_u32(
    ui: &mut Ui,
    label: &str,
    value: &mut u32,
    range: RangeInclusive<u32>,
    width: f32,
) -> bool {
    // The number sits on the modal's right edge with its label immediately to
    // its left, so both labels and both fields line up on the right.
    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let changed = spinbox_u32(ui, value, range, width);
            ui.label(
                RichText::new(label)
                    .size(12.5)
                    .color(ui.visuals().weak_text_color()),
            );
            changed
        })
        .inner
    })
    .inner
}

/// Add a spinbox first and its label second. In a right-to-left parent this
/// leaves the label on the left and the number on the right.
fn rtl_labeled_spinbox_u32(
    ui: &mut Ui,
    label: &str,
    value: &mut u32,
    range: RangeInclusive<u32>,
    width: f32,
) -> bool {
    let changed = spinbox_u32(ui, value, range, width);
    ui.label(
        RichText::new(label)
            .size(12.5)
            .color(ui.visuals().weak_text_color()),
    );
    changed
}

fn spinbox_u32(ui: &mut Ui, value: &mut u32, range: RangeInclusive<u32>, width: f32) -> bool {
    let mut changed = false;
    let (min, max) = (*range.start(), *range.end());

    ui.allocate_ui_with_layout(
        vec2(width + 16.0, 28.0),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.set_width(width + 16.0);
            ui.spacing_mut().item_spacing.x = 0.0;

            changed |= ui
                .add_sized(
                    vec2(width, 28.0),
                    egui::DragValue::new(value).range(range).speed(1.0),
                )
                .changed();

            ui.allocate_ui_with_layout(vec2(16.0, 28.0), Layout::top_down(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;

                if spin_arrow(ui, SpinDirection::Up) {
                    let next = (*value + 1).min(max);
                    if next != *value {
                        *value = next;
                        changed = true;
                    }
                }
                if spin_arrow(ui, SpinDirection::Down) {
                    let next = (*value).saturating_sub(1).max(min);
                    if next != *value {
                        *value = next;
                        changed = true;
                    }
                }
            });
        },
    );

    changed
}

fn spin_arrow(ui: &mut Ui, direction: SpinDirection) -> bool {
    let (rect, response) = ui.allocate_exact_size(vec2(16.0, 14.0), Sense::click());

    if response.hovered() || response.is_pointer_button_down_on() {
        let visuals = ui.style().interact(&response);
        ui.painter()
            .rect_filled(rect, CornerRadius::same(3), visuals.weak_bg_fill);
    }

    let color = ui.style().interact(&response).fg_stroke.color;
    let center = rect.center();
    let points = match direction {
        SpinDirection::Up => vec![
            pos2(center.x, center.y - 3.0),
            pos2(center.x - 4.0, center.y + 2.0),
            pos2(center.x + 4.0, center.y + 2.0),
        ],
        SpinDirection::Down => vec![
            pos2(center.x, center.y + 3.0),
            pos2(center.x - 4.0, center.y - 2.0),
            pos2(center.x + 4.0, center.y - 2.0),
        ],
    };

    ui.painter()
        .add(egui::Shape::convex_polygon(points, color, Stroke::NONE));

    let now = ui.input(|input| input.time);
    let was_held = ui.data(|data| data.get_temp::<SpinHold>(response.id).is_some());
    let press = SpinPress {
        down_on_arrow: response.is_pointer_button_down_on(),
        was_held,
        primary_down: ui.input(|input| input.pointer.primary_down()),
    };
    let (stepped, repaint_in) = if press.holds_arrow() {
        let (stepped, repaint_in) = ui.data_mut(|data| {
            let hold = data.get_temp_mut_or_insert_with(response.id, || SpinHold::new(now));
            let stepped = hold.step_due(now);
            if stepped {
                hold.record_step(now);
            }
            (stepped, hold.next_repaint_in(now))
        });
        (stepped, Some(repaint_in))
    } else {
        ui.data_mut(|data| data.remove::<SpinHold>(response.id));
        // A pointer click already stepped on press, so suppress the click that
        // egui reports when the button is released.
        (!was_held && response.clicked(), None)
    };

    if let Some(repaint_in) = repaint_in {
        ui.ctx().request_repaint_after(repaint_in);
    }

    stepped
}

fn settings_button(ui: &mut Ui, palette: &Palette, kind: RuleSettings) -> bool {
    let (rect, response) = ui.allocate_exact_size(vec2(24.0, 24.0), Sense::click());

    if response.hovered() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(5), palette.button_hover);
    } else if response.is_pointer_button_down_on() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(5), palette.button_active);
    }

    let color = if response.hovered() {
        palette.accent
    } else {
        palette.secondary
    };
    paint_gear(ui.painter(), rect.center(), color);

    let clicked = response.clicked();
    response.on_hover_text(kind.tooltip());
    clicked
}

/// Rounds the custom headerbar and footer unless the window is maximized.
const WINDOW_CORNER_RADIUS: u8 = 12;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WindowCorners {
    Rounded,
    Square,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WindowSurface {
    Transparent,
    Opaque,
}

impl WindowCorners {
    fn from_context(ctx: &egui::Context) -> Self {
        let maximized = ctx.input(|input| input.viewport().maximized.unwrap_or(false));
        if maximized {
            Self::Square
        } else {
            Self::Rounded
        }
    }

    fn radius(self) -> u8 {
        match self {
            Self::Rounded => WINDOW_CORNER_RADIUS,
            Self::Square => 0,
        }
    }
}

fn handle_window_resize(ctx: &egui::Context) {
    let Some(position) = ctx.input(|input| input.pointer.hover_pos()) else {
        return;
    };

    let rect = ctx.content_rect();
    let edge = 6.0;
    let left = position.x <= rect.left() + edge;
    let right = position.x >= rect.right() - edge;
    let top = position.y <= rect.top() + edge;
    let bottom = position.y >= rect.bottom() - edge;

    let direction = match (left, right, top, bottom) {
        (true, _, true, _) => Some(ResizeDirection::NorthWest),
        (_, true, true, _) => Some(ResizeDirection::NorthEast),
        (true, _, _, true) => Some(ResizeDirection::SouthWest),
        (_, true, _, true) => Some(ResizeDirection::SouthEast),
        (true, _, _, _) => Some(ResizeDirection::West),
        (_, true, _, _) => Some(ResizeDirection::East),
        (_, _, true, _) => Some(ResizeDirection::North),
        (_, _, _, true) => Some(ResizeDirection::South),
        _ => None,
    };

    let Some(direction) = direction else {
        return;
    };

    ctx.set_cursor_icon(match direction {
        ResizeDirection::NorthWest => CursorIcon::ResizeNorthWest,
        ResizeDirection::NorthEast => CursorIcon::ResizeNorthEast,
        ResizeDirection::SouthWest => CursorIcon::ResizeSouthWest,
        ResizeDirection::SouthEast => CursorIcon::ResizeSouthEast,
        ResizeDirection::West => CursorIcon::ResizeWest,
        ResizeDirection::East => CursorIcon::ResizeEast,
        ResizeDirection::North => CursorIcon::ResizeNorth,
        ResizeDirection::South => CursorIcon::ResizeSouth,
    });

    if ctx.input(|input| input.pointer.primary_pressed()) {
        ctx.send_viewport_cmd(ViewportCommand::BeginResize(direction));
    }
}

fn window_control_button(ui: &mut Ui, palette: &Palette, icon: WindowControlIcon) -> bool {
    let (rect, response) = ui.allocate_exact_size(vec2(24.0, 24.0), Sense::click());

    if response.is_pointer_button_down_on() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(7), palette.button_active);
    } else if response.hovered() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(7), palette.button_hover);
    }

    let color = if response.hovered() || response.is_pointer_button_down_on() {
        palette.text
    } else {
        palette.secondary
    };
    let center = rect.center();
    let painter = ui.painter();
    let stroke = Stroke::new(1.6, color);

    match icon {
        WindowControlIcon::Close => {
            painter.line_segment(
                [
                    pos2(center.x - 4.0, center.y - 4.0),
                    pos2(center.x + 4.0, center.y + 4.0),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    pos2(center.x - 4.0, center.y + 4.0),
                    pos2(center.x + 4.0, center.y - 4.0),
                ],
                stroke,
            );
        }
        WindowControlIcon::Minimize => {
            painter.line_segment(
                [
                    pos2(center.x - 6.0, center.y + 3.0),
                    pos2(center.x + 6.0, center.y + 3.0),
                ],
                stroke,
            );
        }
        WindowControlIcon::Maximize(maximized) => {
            if maximized {
                painter.rect_stroke(
                    Rect::from_center_size(center + vec2(-1.5, 1.5), vec2(9.0, 9.0)),
                    CornerRadius::same(1),
                    stroke,
                    StrokeKind::Inside,
                );
                painter.rect_stroke(
                    Rect::from_center_size(center + vec2(1.5, -1.5), vec2(9.0, 9.0)),
                    CornerRadius::same(1),
                    stroke,
                    StrokeKind::Inside,
                );
            } else {
                painter.rect_stroke(
                    Rect::from_center_size(center, vec2(10.0, 10.0)),
                    CornerRadius::same(1),
                    stroke,
                    StrokeKind::Inside,
                );
            }
        }
    }

    let clicked = response.clicked();
    response.on_hover_text(match icon {
        WindowControlIcon::Close => "Close",
        WindowControlIcon::Minimize => "Minimize",
        WindowControlIcon::Maximize(false) => "Maximize",
        WindowControlIcon::Maximize(true) => "Restore",
    });
    clicked
}

fn paint_gear(painter: &egui::Painter, center: egui::Pos2, color: Color32) {
    painter.circle_stroke(center, 5.0, Stroke::new(1.4, color));
    painter.circle_filled(center, 1.8, color);

    for index in 0..8u8 {
        let angle = std::f32::consts::TAU * f32::from(index) / 8.0;
        let (sin, cos) = angle.sin_cos();
        painter.line_segment(
            [
                pos2(center.x + cos * 5.0, center.y + sin * 5.0),
                pos2(center.x + cos * 7.5, center.y + sin * 7.5),
            ],
            Stroke::new(1.5, color),
        );
    }
}

fn combo_insert_anchor(ui: &mut Ui, anchor: &mut InsertAnchor) -> bool {
    let mut changed = false;
    ComboBox::from_id_salt("insert_anchor")
        .selected_text(match *anchor {
            InsertAnchor::Before => "Before",
            InsertAnchor::After => "After",
        })
        .width(BEFORE_AFTER_WIDTH)
        .show_ui(ui, |ui| {
            changed |= ui
                .selectable_value(anchor, InsertAnchor::Before, "Before")
                .changed();
            changed |= ui
                .selectable_value(anchor, InsertAnchor::After, "After")
                .changed();
        });
    changed
}

fn combo_character_origin(ui: &mut Ui, id_salt: &str, origin: &mut CharacterOrigin) -> bool {
    let mut changed = false;
    ComboBox::from_id_salt(id_salt)
        .selected_text(match *origin {
            CharacterOrigin::Before => "Before",
            CharacterOrigin::After => "After",
        })
        .width(BEFORE_AFTER_WIDTH)
        .show_ui(ui, |ui| {
            changed |= ui
                .selectable_value(origin, CharacterOrigin::Before, "Before")
                .changed();
            changed |= ui
                .selectable_value(origin, CharacterOrigin::After, "After")
                .changed();
        });
    changed
}

fn combo_move_anchor(ui: &mut Ui, id_salt: &str, anchor: &mut MoveAnchor) -> bool {
    let mut changed = false;
    ComboBox::from_id_salt(id_salt)
        .selected_text(match *anchor {
            MoveAnchor::Start => "Start",
            MoveAnchor::End => "End",
        })
        .width(BEFORE_AFTER_WIDTH)
        .show_ui(ui, |ui| {
            changed |= ui
                .selectable_value(anchor, MoveAnchor::Start, "Start")
                .changed();
            changed |= ui
                .selectable_value(anchor, MoveAnchor::End, "End")
                .changed();
        });
    changed
}

fn combo_serialize_position(
    ui: &mut Ui,
    position: &mut SerializePosition,
    prefix: &mut String,
    suffix: &mut String,
) -> bool {
    let old_position = *position;
    let mut changed = false;
    ComboBox::from_id_salt("serialize_position")
        .selected_text(match *position {
            SerializePosition::After => "After",
            SerializePosition::Before => "Before",
        })
        .width(BEFORE_AFTER_WIDTH)
        .show_ui(ui, |ui| {
            changed |= ui
                .selectable_value(position, SerializePosition::After, "After")
                .changed();
            changed |= ui
                .selectable_value(position, SerializePosition::Before, "Before")
                .changed();
        });

    if old_position != *position {
        let after_default = prefix.as_str() == " " && suffix.is_empty();
        let before_default = prefix.is_empty() && suffix.as_str() == " ";

        match (old_position, *position) {
            (SerializePosition::After, SerializePosition::Before) if after_default => {
                prefix.clear();
                suffix.clear();
                suffix.push(' ');
            }
            (SerializePosition::Before, SerializePosition::After) if before_default => {
                prefix.clear();
                prefix.push(' ');
                suffix.clear();
            }
            _ => {}
        }
    }

    changed
}

fn combo_case_mode(ui: &mut Ui, mode: &mut CaseMode) -> bool {
    let mut changed = false;
    ComboBox::from_id_salt("case_mode")
        .selected_text(match *mode {
            CaseMode::Lower => "lowercase",
            CaseMode::Title => "Title Case",
            CaseMode::Upper => "UPPERCASE",
        })
        .width(110.0)
        .show_ui(ui, |ui| {
            changed |= ui
                .selectable_value(mode, CaseMode::Lower, "lowercase")
                .changed();
            changed |= ui
                .selectable_value(mode, CaseMode::Title, "Title Case")
                .changed();
            changed |= ui
                .selectable_value(mode, CaseMode::Upper, "UPPERCASE")
                .changed();
        });
    changed
}

fn combo_sort_method(ui: &mut Ui, method: &mut SortMethod) -> bool {
    let mut changed = false;
    ComboBox::from_id_salt("sort_method")
        .selected_text(match *method {
            SortMethod::Original => "Original order",
            SortMethod::Name => "Name",
            SortMethod::Created => "Created",
            SortMethod::Modified => "Modified",
        })
        .width(120.0)
        .show_ui(ui, |ui| {
            changed |= ui
                .selectable_value(method, SortMethod::Original, "Original order")
                .changed();
            changed |= ui
                .selectable_value(method, SortMethod::Name, "Name")
                .changed();
            changed |= ui
                .selectable_value(method, SortMethod::Created, "Created")
                .changed();
            changed |= ui
                .selectable_value(method, SortMethod::Modified, "Modified")
                .changed();
        });
    changed
}

fn style_controls(ui: &mut Ui, palette: &Palette) {
    let widgets = &mut ui.visuals_mut().widgets;
    widgets.inactive.bg_fill = palette.background;
    widgets.inactive.bg_stroke = Stroke::new(1.0, palette.border);
    widgets.hovered.bg_fill = palette.background;
    widgets.hovered.bg_stroke = Stroke::new(1.0, palette.accent);
    widgets.active.bg_fill = palette.background;
    widgets.active.bg_stroke = Stroke::new(1.0, palette.accent);
}

fn paint_severity_dot(ui: &mut Ui, severity: Severity, palette: &Palette) {
    let (rect, _) = ui.allocate_exact_size(vec2(12.0, 18.0), Sense::hover());
    let color = match severity {
        Severity::Error => palette.danger,
        Severity::Warning => palette.warning,
        Severity::Info => palette.secondary,
    };
    ui.painter().circle_filled(rect.center(), 4.0, color);
}

fn paint_type_cell(ui: &mut Ui, extension: &str, palette: &Palette) {
    let (icon_rect, _) = ui.allocate_exact_size(vec2(15.0, 19.0), Sense::hover());
    let icon_rect = icon_rect.shrink2(vec2(1.0, 1.0));
    let painter = ui.painter();
    painter.rect_filled(icon_rect, CornerRadius::same(3), palette.stripe);
    painter.rect_stroke(
        icon_rect,
        CornerRadius::same(3),
        Stroke::new(1.0, palette.border),
        StrokeKind::Inside,
    );

    let fold = 5.0;
    painter.line_segment(
        [
            pos2(icon_rect.right() - fold, icon_rect.top()),
            pos2(icon_rect.right() - fold, icon_rect.top() + fold),
        ],
        Stroke::new(1.0, palette.border),
    );
    painter.line_segment(
        [
            pos2(icon_rect.right() - fold, icon_rect.top() + fold),
            pos2(icon_rect.right(), icon_rect.top() + fold),
        ],
        Stroke::new(1.0, palette.border),
    );

    let label = if extension.is_empty() {
        "file".to_owned()
    } else {
        extension.to_lowercase()
    };
    ui.label(RichText::new(label).size(12.0).color(palette.secondary));
}

fn install_nemo_notice() -> Notice {
    match crate::nemo::install() {
        Ok(_) => Notice {
            text: "Added to Nemo's context menu.".to_owned(),
            error: false,
        },
        Err(error) => Notice {
            text: format!("Could not add the Nemo action: {error}"),
            error: true,
        },
    }
}

fn remove_nemo_notice() -> Notice {
    match crate::nemo::remove() {
        Ok(()) => Notice {
            text: "Removed the Nemo action.".to_owned(),
            error: false,
        },
        Err(error) => Notice {
            text: format!("Could not remove the Nemo action: {error}"),
            error: true,
        },
    }
}

fn install_desktop_notice() -> Notice {
    match crate::desktop::install() {
        Ok(_) => Notice {
            text: "Added to the applications menu. Close and reopen Rename RX to refresh \
                   the dock icon."
                .to_owned(),
            error: false,
        },
        Err(error) => Notice {
            text: format!("Could not add the desktop entry: {error}"),
            error: true,
        },
    }
}

fn remove_desktop_notice() -> Notice {
    match crate::desktop::remove() {
        Ok(()) => Notice {
            text: "Removed the desktop entry.".to_owned(),
            error: false,
        },
        Err(error) => Notice {
            text: format!("Could not remove the desktop entry: {error}"),
            error: true,
        },
    }
}

fn remove_legacy_launcher_notice() -> Notice {
    match crate::desktop::remove_legacy_launcher() {
        Ok(()) => Notice {
            text: "Removed the old launcher entry.".to_owned(),
            error: false,
        },
        Err(error) => Notice {
            text: format!("Could not remove the old launcher: {error}"),
            error: true,
        },
    }
}

fn install_nautilus_notice() -> Notice {
    match crate::nautilus::install() {
        Ok(_) => Notice {
            text: "Added to Nautilus. Run nautilus --quit and reopen it to load the action."
                .to_owned(),
            error: false,
        },
        Err(error) => Notice {
            text: format!("Could not add the Nautilus action: {error}"),
            error: true,
        },
    }
}

fn remove_nautilus_notice() -> Notice {
    match crate::nautilus::remove() {
        Ok(()) => Notice {
            text: "Removed from Nautilus. Run nautilus --quit and reopen it to unload it."
                .to_owned(),
            error: false,
        },
        Err(error) => Notice {
            text: format!("Could not remove the Nautilus action: {error}"),
            error: true,
        },
    }
}

fn install_thunar_notice() -> Notice {
    match crate::thunar::install() {
        Ok(_) => Notice {
            text: "Added to Thunar. Restart Thunar to load the action.".to_owned(),
            error: false,
        },
        Err(error) => Notice {
            text: format!("Could not add the Thunar action: {error}"),
            error: true,
        },
    }
}

fn remove_thunar_notice() -> Notice {
    match crate::thunar::remove() {
        Ok(()) => Notice {
            text: "Removed from Thunar. Restart Thunar to unload it.".to_owned(),
            error: false,
        },
        Err(error) => Notice {
            text: format!("Could not remove the Thunar action: {error}"),
            error: true,
        },
    }
}

fn install_dolphin_notice() -> Notice {
    match crate::dolphin::install() {
        Ok(_) => Notice {
            text: "Added to Dolphin.".to_owned(),
            error: false,
        },
        Err(error) => Notice {
            text: format!("Could not add the Dolphin action: {error}"),
            error: true,
        },
    }
}

fn remove_dolphin_notice() -> Notice {
    match crate::dolphin::remove() {
        Ok(()) => Notice {
            text: "Removed from Dolphin.".to_owned(),
            error: false,
        },
        Err(error) => Notice {
            text: format!("Could not remove the Dolphin action: {error}"),
            error: true,
        },
    }
}

fn tools_column(
    ui: &mut Ui,
    palette: &Palette,
    title: &str,
    tools: &[Tool],
    column: ToolColumn,
    toggled: &mut Option<(Tool, bool)>,
) {
    let visible = matches!(column, ToolColumn::Visible);

    header_label(ui, &format!("{title} ({})", tools.len()), palette);
    ui.add_space(8.0);

    if tools.is_empty() {
        ui.label(
            RichText::new(if visible {
                "No visible tools."
            } else {
                "No hidden tools."
            })
            .size(12.0)
            .color(palette.secondary),
        );
        return;
    }

    ui.spacing_mut().item_spacing.y = 4.0;
    for &tool in tools {
        let mut value = visible;

        if ui.checkbox(&mut value, tool.label()).changed() {
            // Toggling moves the tool to the other column on the next frame.
            *toggled = Some((tool, !visible));
        }
    }
}

fn preset_row(ui: &mut Ui, name: &str, state: PresetRowState, palette: &Palette) -> egui::Response {
    let selected = matches!(state, PresetRowState::Selected);
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 36.0), Sense::click());

    let fill = if selected {
        palette.selection
    } else if response.hovered() {
        palette.button_hover
    } else {
        palette.input
    };
    let border = if selected {
        palette.accent
    } else {
        palette.border
    };
    ui.painter().rect(
        rect,
        CornerRadius::same(7),
        fill,
        Stroke::new(if selected { 1.5 } else { 1.0 }, border),
        StrokeKind::Inside,
    );

    ui.painter().text(
        pos2(rect.left() + 12.0, rect.center().y),
        Align2::LEFT_CENTER,
        name,
        FontId::proportional(13.5),
        palette.text,
    );

    let chevron_color = if selected {
        palette.accent
    } else {
        palette.secondary
    };
    let chevron_x = rect.right() - 15.0;
    let chevron_y = rect.center().y;
    let chevron = Stroke::new(1.4, chevron_color);
    ui.painter().line_segment(
        [
            pos2(chevron_x - 3.0, chevron_y - 4.0),
            pos2(chevron_x + 1.0, chevron_y),
        ],
        chevron,
    );
    ui.painter().line_segment(
        [
            pos2(chevron_x + 1.0, chevron_y),
            pos2(chevron_x - 3.0, chevron_y + 4.0),
        ],
        chevron,
    );

    response.on_hover_cursor(CursorIcon::PointingHand)
}

fn modal_frame(palette: &Palette) -> Frame {
    Frame::new()
        .fill(palette.surface)
        .inner_margin(Margin::same(24))
        .corner_radius(CornerRadius::same(12))
        .stroke(Stroke::new(1.0, palette.border))
        .shadow(Shadow {
            offset: [0, 8],
            blur: 32,
            spread: 0,
            color: Color32::from_black_alpha(if palette.dark { 110 } else { 36 }),
        })
}

fn paint_empty_icon(ui: &mut Ui, palette: &Palette) {
    let size = vec2(88.0, 104.0);
    let (outer_rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let icon_rect = Rect::from_center_size(outer_rect.center(), size);
    let painter = ui.painter();

    painter.rect_filled(icon_rect, CornerRadius::same(14), palette.surface);
    painter.rect_stroke(
        icon_rect,
        CornerRadius::same(14),
        Stroke::new(1.5, palette.border),
        StrokeKind::Inside,
    );

    // Folded top-right corner.
    let fold = 26.0;
    let right_top = icon_rect.right_top();
    let fold_points = vec![
        pos2(right_top.x - fold, right_top.y),
        pos2(right_top.x, right_top.y),
        pos2(right_top.x, right_top.y + fold),
    ];
    painter.add(egui::Shape::convex_polygon(
        fold_points,
        palette.header,
        Stroke::NONE,
    ));
    painter.line_segment(
        [
            pos2(right_top.x - fold, right_top.y),
            pos2(right_top.x - fold, right_top.y + fold),
        ],
        Stroke::new(1.5, palette.border),
    );
    painter.line_segment(
        [
            pos2(right_top.x - fold, right_top.y + fold),
            pos2(right_top.x, right_top.y + fold),
        ],
        Stroke::new(1.5, palette.border),
    );

    // Text lines.
    let left = icon_rect.left() + 18.0;
    let right = icon_rect.right() - 18.0;
    for (index, width) in [1.0_f32, 1.0, 0.6].into_iter().enumerate() {
        let offset = f32::from(u8::try_from(index).unwrap_or(u8::MAX));
        let y = icon_rect.top() + 50.0 + offset * 13.0;
        painter.line_segment(
            [pos2(left, y), pos2(left + (right - left) * width, y)],
            Stroke::new(3.0, palette.border),
        );
    }

    // Add badge.
    let badge_center = pos2(icon_rect.right() - 4.0, icon_rect.bottom() - 4.0);
    painter.circle_filled(badge_center, 18.0, palette.accent);
    painter.line_segment(
        [badge_center - vec2(8.0, 0.0), badge_center + vec2(8.0, 0.0)],
        Stroke::new(2.5, palette.on_accent),
    );
    painter.line_segment(
        [badge_center - vec2(0.0, 8.0), badge_center + vec2(0.0, 8.0)],
        Stroke::new(2.5, palette.on_accent),
    );
}

#[cfg(test)]
mod tests {
    use std::ffi::{OsStr, OsString};

    use super::*;

    #[test]
    fn window_corners_are_square_only_when_maximized() {
        assert_eq!(WindowCorners::Rounded.radius(), WINDOW_CORNER_RADIUS);
        assert_eq!(WindowCorners::Square.radius(), 0);
    }

    #[test]
    fn rename_summary_reports_one_renamed_file() {
        let summary = RenameSummary {
            renamed: 1,
            failures: 0,
        };

        assert_eq!(summary.status_line(), "1 file renamed");
        assert_eq!(summary.headline(), "1 file was renamed successfully.");
        assert_eq!(summary.reload_warning(), None);
    }

    #[test]
    fn rename_summary_reports_failures_separately() {
        let summary = RenameSummary {
            renamed: 3,
            failures: 2,
        };

        assert_eq!(summary.status_line(), "3 renamed; 2 could not be reloaded");
        assert_eq!(summary.headline(), "3 files were renamed successfully.");
        assert_eq!(
            summary.reload_warning().as_deref(),
            Some("2 files could not be reloaded and were removed from the list."),
            "the warning must explain why the entries left the list"
        );

        let single = RenameSummary {
            renamed: 0,
            failures: 1,
        };
        assert_eq!(
            single.reload_warning().as_deref(),
            Some("1 file could not be reloaded and was removed from the list."),
            "a single failure must use the singular wording"
        );
    }

    #[test]
    fn spin_hold_survives_the_egui_click_window() {
        let started_on_arrow = SpinPress {
            down_on_arrow: true,
            was_held: false,
            primary_down: true,
        };
        let after_click_window = SpinPress {
            down_on_arrow: false,
            was_held: true,
            primary_down: true,
        };
        let released = SpinPress {
            down_on_arrow: false,
            was_held: true,
            primary_down: false,
        };
        let started_elsewhere = SpinPress {
            down_on_arrow: false,
            was_held: false,
            primary_down: true,
        };
        let secondary_press = SpinPress {
            down_on_arrow: true,
            was_held: false,
            primary_down: false,
        };

        assert!(
            started_on_arrow.holds_arrow(),
            "a press on the arrow must start the hold"
        );
        assert!(
            after_click_window.holds_arrow(),
            "the hold must continue after egui stops seeing a click"
        );
        assert!(
            !released.holds_arrow(),
            "releasing the button must stop the hold"
        );
        assert!(
            !started_elsewhere.holds_arrow(),
            "another widget's press must not start this arrow"
        );
        assert!(
            !secondary_press.holds_arrow(),
            "only the primary button may start or continue a hold"
        );
    }

    #[test]
    fn spin_hold_steps_immediately_on_press() {
        let hold = SpinHold::new(10.0);
        assert!(
            hold.step_due(10.0),
            "the first press must step without waiting"
        );
    }

    #[test]
    fn spin_hold_waits_before_repeating() {
        let mut hold = SpinHold::new(10.0);
        hold.record_step(10.0);

        assert!(
            !hold.step_due(10.0 + SPIN_HOLD_DELAY_SECS - 0.001),
            "the hold must wait for the initial delay"
        );
        assert!(
            hold.step_due(10.0 + SPIN_HOLD_DELAY_SECS + 0.001),
            "the first repeat must fire after the initial delay"
        );
    }

    #[test]
    fn spin_hold_repeats_at_the_configured_interval() {
        let mut hold = SpinHold::new(10.0);
        hold.record_step(10.0);

        let repeat_at = 10.0 + SPIN_HOLD_DELAY_SECS;
        assert!(hold.step_due(repeat_at), "the first repeat must be due");
        hold.record_step(repeat_at);

        assert!(
            !hold.step_due(repeat_at + SPIN_HOLD_INTERVAL_SECS / 2.0),
            "repeats must not run faster than the interval"
        );
        assert!(
            hold.step_due(repeat_at + SPIN_HOLD_INTERVAL_SECS + 0.001),
            "the next repeat must fire after the interval"
        );
    }

    #[test]
    fn max_original_width_keeps_preview_minimum() {
        let spacing = 8.0;
        let table_width = 800.0;
        let max = original_column_max_width(table_width, spacing);
        let used = INDEX_COLUMN_MAX_WIDTH
            + max
            + TYPE_COLUMN_MAX_WIDTH
            + PREVIEW_MIN_WIDTH
            + CREATED_COLUMN_MAX_WIDTH
            + spacing * 4.0;

        assert!(
            (used - table_width).abs() < 0.01,
            "max width {max} uses {used} of {table_width}"
        );

        let narrow = original_column_max_width(300.0, spacing);
        assert!(
            (narrow - ORIGINAL_COLUMN_MIN_WIDTH).abs() < 0.01,
            "narrow tables must fall back to the minimum width, got {narrow}"
        );
    }

    #[test]
    fn created_width_moves_inversely_with_the_preview_boundary() {
        let wider_preview = resized_created_width(CREATED_COLUMN_DEFAULT_WIDTH, 10.0);
        let wider_created = resized_created_width(CREATED_COLUMN_DEFAULT_WIDTH, -10.0);

        assert!(
            (wider_preview - (CREATED_COLUMN_DEFAULT_WIDTH - 10.0)).abs() < 0.01,
            "dragging right must shrink Created, got {wider_preview}"
        );
        assert!(
            (wider_created - (CREATED_COLUMN_DEFAULT_WIDTH + 10.0)).abs() < 0.01,
            "dragging left must grow Created, got {wider_created}"
        );
        assert!(
            (resized_created_width(CREATED_COLUMN_DEFAULT_WIDTH, 100.0) - CREATED_COLUMN_MIN_WIDTH)
                .abs()
                < 0.01,
            "Created must stop at its minimum width"
        );
        assert!(
            (resized_created_width(CREATED_COLUMN_DEFAULT_WIDTH, -100.0)
                - CREATED_COLUMN_MAX_WIDTH)
                .abs()
                < 0.01,
            "Created must stop at its maximum width"
        );
    }

    #[test]
    fn new_window_command_forwards_the_activation_token() {
        let command = new_instance_command(
            PathBuf::from("/tmp/rename-rx"),
            &[PathBuf::from("/tmp/a.txt")],
            Some("token-123"),
        );

        let args: Vec<OsString> = command.get_args().map(OsStr::to_owned).collect();
        assert_eq!(
            args,
            vec![
                OsString::from("--new-instance"),
                OsString::from("--"),
                OsString::from("/tmp/a.txt"),
            ]
        );

        let token = command
            .get_envs()
            .find(|(key, _)| *key == OsStr::new("XDG_ACTIVATION_TOKEN"))
            .and_then(|(_, value)| value);
        assert_eq!(token, Some(OsStr::new("token-123")));
    }

    #[test]
    fn duplicate_insert_index_follows_the_last_rule_of_its_kind() {
        let rules: Vec<Rule> = [
            RuleKind::Replace,
            RuleKind::Insert,
            RuleKind::Replace,
            RuleKind::Prefix,
        ]
        .into_iter()
        .map(Rule::default_for)
        .collect();

        assert_eq!(duplicate_insert_index(&rules, 0), 3);
        assert_eq!(duplicate_insert_index(&rules, 1), 2);
    }

    fn tag_rule(rule: &mut Rule, tag: u32) {
        match rule {
            Rule::Replace(rule) => rule.replace = tag.to_string(),
            Rule::Regex(rule) => rule.replacement = tag.to_string(),
            Rule::Insert(rule) => rule.text = tag.to_string(),
            Rule::Keep(rule) => rule.position = tag,
            Rule::Remove(rule) => rule.position = tag,
            Rule::Move(rule) => rule.offset = tag,
            Rule::Serialize(rule) => rule.prefix = tag.to_string(),
            Rule::Prefix(rule) | Rule::Suffix(rule) => rule.text = tag.to_string(),
            Rule::Case(rule) => {
                rule.mode = match tag {
                    0 => CaseMode::Lower,
                    1 => CaseMode::Title,
                    2 => CaseMode::Upper,
                    _ => unreachable!("case tags are 0..=2"),
                };
            }
            Rule::NewName(_) | Rule::Extension(_) => {
                panic!("rule kind does not support +");
            }
        }
    }

    fn rule_tag(rule: &Rule) -> String {
        match rule {
            Rule::Replace(rule) => rule.replace.clone(),
            Rule::Regex(rule) => rule.replacement.clone(),
            Rule::Insert(rule) => rule.text.clone(),
            Rule::Keep(rule) => rule.position.to_string(),
            Rule::Remove(rule) => rule.position.to_string(),
            Rule::Move(rule) => rule.offset.to_string(),
            Rule::Serialize(rule) => rule.prefix.clone(),
            Rule::Prefix(rule) | Rule::Suffix(rule) => rule.text.clone(),
            Rule::Case(rule) => match rule.mode {
                CaseMode::Lower => "0".to_owned(),
                CaseMode::Title => "1".to_owned(),
                CaseMode::Upper => "2".to_owned(),
            },
            Rule::NewName(_) | Rule::Extension(_) => {
                panic!("rule kind does not support +");
            }
        }
    }

    #[test]
    fn add_duplicate_rule_keeps_every_repeatable_tool_in_order() {
        for tool in Tool::ALL.into_iter().filter(|tool| tool.can_duplicate()) {
            let kind = tool
                .rule_kind()
                .expect("repeatable tools map to a rule kind");
            let mut rules = RuleSet::default();
            let index = rules
                .rules()
                .iter()
                .position(|rule| rule.kind() == kind)
                .expect("the default rule set includes every rule kind");
            tag_rule(&mut rules.rules_mut()[index], 0);

            for tag in 1..=2 {
                let inserted =
                    add_duplicate_rule(&mut rules, index).expect("the source rule index is valid");
                tag_rule(&mut rules.rules_mut()[inserted], tag);
            }

            assert!(rules.rules()[index].enabled(), "{}", tool.label());
            let indices: Vec<usize> = rules
                .rules()
                .iter()
                .enumerate()
                .filter(|(_, rule)| rule.kind() == kind)
                .map(|(index, _)| index)
                .collect();
            assert_eq!(
                indices,
                vec![index, index + 1, index + 2],
                "{} duplicates must stay together",
                tool.label()
            );

            let tags: Vec<String> = rules
                .rules()
                .iter()
                .filter(|rule| rule.kind() == kind)
                .map(rule_tag)
                .collect();
            assert_eq!(
                tags,
                ["0", "1", "2"],
                "{} duplicates must keep their order",
                tool.label()
            );
        }
    }

    #[test]
    fn new_window_command_clears_stale_activation_tokens() {
        let command = new_instance_command(
            PathBuf::from("/tmp/rename-rx"),
            &[PathBuf::from("/tmp/a.txt")],
            None,
        );

        for name in ["XDG_ACTIVATION_TOKEN", "DESKTOP_STARTUP_ID"] {
            let value = command
                .get_envs()
                .find(|(key, _)| *key == OsStr::new(name))
                .map(|(_, value)| value);
            assert_eq!(value, Some(None), "{name} must be removed");
        }
    }
}
