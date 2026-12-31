//! The settings and what follows from them, and the check for a newer version.

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use ferrum_core::Side;
use ferrum_core::keymap::Keymap;
use ferrum_core::remote::device::Shown as _;
use ferrum_core::settings::{Settings, SettingsFile, WindowPlacement};
use ferrum_core::tuning;
use ferrum_core::update::{self, Version};
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyMenu, GetMenu, GetWindowPlacement, IsZoomed, SetMenu, WINDOWPLACEMENT,
};

use super::{App, Prefs, post_error};
use crate::app::chrome;
use crate::app::panel_view::NameLook;
use crate::files::shell;
use crate::remote::dav;
use crate::remote::ssh;
use crate::ui::dialogs::Weight;
use crate::update_check::{self, Checked};
use crate::window::settings_window::{self, Place};
use crate::window::transfer;

/// `FERRUM_SETTINGS` names the file; else see [`SettingsFile::find`].
pub(super) fn settings_file() -> SettingsFile {
    if let Some(path) = std::env::var_os("FERRUM_SETTINGS") {
        return SettingsFile::new(PathBuf::from(path));
    }
    SettingsFile::find(program_folder().as_deref(), profile_folder().as_deref())
}

/// Settings kept here make the program portable.
fn program_folder() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    exe.parent().map(Path::to_path_buf)
}

fn profile_folder() -> Option<PathBuf> {
    let roaming = std::env::var_os("APPDATA")?;
    Some(PathBuf::from(roaming).join(ferrum_core::APP_NAME))
}

/// Seconds since 1970.
fn unix_now() -> u64 {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    now.map_or(0, |time| time.as_secs())
}

impl Prefs {
    /// Takes what differs between `before` and `after`, and leaves the rest.
    pub(super) fn take_changes(&mut self, before: &Prefs, after: &Prefs) {
        macro_rules! take {
            ($($field:ident)*) => {$(
                if after.$field != before.$field {
                    self.$field = after.$field.clone();
                }
            )*};
        }
        take!(theme font function_keys programs_first full_names fit_columns folder_brackets);
        take!(icons tuning keys extension_colors editor unrar rar unpack_ask_gb unpack_ask_files);
        take!(compare_seconds update_check lock_split servers certificates);
    }
}

impl From<&Settings> for Prefs {
    fn from(settings: &Settings) -> Self {
        Self {
            theme: settings.theme,
            font: settings.font.clone(),
            function_keys: settings.function_keys,
            programs_first: settings.programs_first,
            full_names: settings.full_names,
            fit_columns: settings.fit_columns,
            folder_brackets: settings.folder_brackets,
            lock_split: settings.lock_split,
            keys: settings.keys.clone(),
            icons: settings.icons,
            extension_colors: settings.extension_colors.clone(),
            tuning: settings.tuning.clone(),
            editor: settings.editor.clone(),
            unrar: settings.unrar.clone(),
            rar: settings.rar.clone(),
            unpack_ask_gb: settings.unpack_ask_gb,
            unpack_ask_files: settings.unpack_ask_files,
            compare_seconds: settings.compare_seconds,
            update_check: settings.update_check,
            update_checked: settings.update_checked,
            update_found: settings.update_found.clone(),
            branch: settings.branch.clone(),
            rename_presets: settings.rename_presets.clone(),
            rename_typed: settings.rename_typed.clone(),
            sync_masks: settings.sync_masks.clone(),
            new_folders: settings.new_folders.clone(),
            servers: settings.servers.clone(),
            certificates: settings.certificates.clone(),
            copy: settings.copy.clone(),
        }
    }
}

impl App {
    /// The session as it stands, for the settings file.
    fn current_settings(&self) -> Settings {
        let mut prefs = self.prefs.borrow().clone();
        // Somebody may have edited the file since it was read.
        if let Some(settings) = self.settings.borrow().read() {
            prefs.take_changes(&self.on_disk.borrow(), &Prefs::from(&settings));
        }
        let mut settings = Settings {
            split: self.split.get(),
            theme: prefs.theme,
            font: prefs.font,
            function_keys: prefs.function_keys,
            programs_first: prefs.programs_first,
            full_names: prefs.full_names,
            fit_columns: prefs.fit_columns,
            folder_brackets: prefs.folder_brackets,
            lock_split: prefs.lock_split,
            keys: prefs.keys,
            icons: prefs.icons,
            extension_colors: prefs.extension_colors,
            tuning: prefs.tuning,
            editor: prefs.editor,
            unrar: prefs.unrar,
            rar: prefs.rar,
            unpack_ask_gb: prefs.unpack_ask_gb,
            unpack_ask_files: prefs.unpack_ask_files,
            compare_seconds: prefs.compare_seconds,
            update_check: prefs.update_check,
            update_checked: prefs.update_checked,
            update_found: prefs.update_found,
            branch: prefs.branch,
            rename_presets: prefs.rename_presets,
            rename_typed: prefs.rename_typed,
            sync_masks: prefs.sync_masks,
            new_folders: prefs.new_folders,
            servers: prefs.servers,
            certificates: prefs.certificates,
            copy: prefs.copy,
            ..Settings::default()
        };
        let dpi = self.dpi.get();
        if let Ok(nav) = self.nav.try_borrow() {
            settings.active = nav.active();
            for side in [Side::Left, Side::Right] {
                let panel = &mut settings.panels[side.index()];
                *panel = nav.tabs_to_save(side);
                panel.columns = self.view(side).column_widths(dpi);
            }
        }
        let mut placement = WINDOWPLACEMENT {
            length: size_of::<WINDOWPLACEMENT>() as u32,
            ..Default::default()
        };
        // SAFETY: `self.hwnd` is live; `placement` has its length set.
        if unsafe { GetWindowPlacement(self.hwnd, &mut placement) }.is_ok() {
            let rect = placement.rcNormalPosition;
            settings.window = Some(WindowPlacement {
                x: rect.left,
                y: rect.top,
                width: rect.right - rect.left,
                height: rect.bottom - rect.top,
                // SAFETY: plain query of a live window.
                maximized: unsafe { IsZoomed(self.hwnd) }.as_bool(),
            });
        }
        settings
    }

    pub(super) fn save_settings(&self) {
        let settings = self.current_settings();
        let saved = self.settings.borrow().save(&settings);
        if saved.is_ok() {
            *self.on_disk.borrow_mut() = Prefs::from(&settings);
        }
        if let Err(error) = saved {
            eprintln!(
                "{}: could not save settings to {}: {error}",
                ferrum_core::APP_NAME,
                self.settings.borrow().path().shown()
            );
        }
    }

    /// Applies the preferences: shortcuts, menu, function-key bar and
    /// colors. Reports shortcuts that could not be used.
    pub(super) fn apply_preferences(&self) {
        let prefs = self.prefs.borrow().clone();
        let (keymap, problems) = Keymap::with_overrides(&prefs.keys);
        if !problems.is_empty() {
            post_error(
                self.hwnd.0 as usize,
                format!(
                    "Some shortcuts in the settings file were not used:\n\n{}",
                    problems.join("\n")
                ),
            );
        }
        let newer = Version::parse(&prefs.update_found).filter(|version| version.is_newer());
        let newer = newer.map(|version| version.to_string());
        if let Ok(menu) = chrome::build_menu(&keymap, newer.as_deref()) {
            // SAFETY: the new bar replaces the old one, which is destroyed
            // after it is no longer attached.
            unsafe {
                let old = GetMenu(self.hwnd);
                let _ = SetMenu(self.hwnd, Some(menu));
                if !old.is_invalid() {
                    let _ = DestroyMenu(old);
                }
            }
        }
        self.strip.set_labels(&keymap);
        self.strip.show(prefs.function_keys);
        let programs_first = prefs.programs_first;
        let look = NameLook {
            full: prefs.full_names,
            brackets: prefs.folder_brackets,
        };
        let fit = prefs.fit_columns;
        drop(prefs);
        self.edit_model(|nav| nav.set_programs_first(programs_first));
        *self.keymap.borrow_mut() = keymap;
        self.refresh_theme();
        // After the fonts, which the widths depend on.
        if let Ok(nav) = self.nav.try_borrow() {
            for view in &self.views {
                view.set_column_options(look, fit, nav.panel(view.side), &self.separator);
            }
        }
    }

    /// Takes over what was edited in the file.
    pub(super) fn reload_settings(&self) {
        let Some(settings) = self.settings.borrow().read() else {
            return;
        };
        let file = Prefs::from(&settings);
        let before = self.on_disk.replace(file.clone());
        self.change_prefs(&before, &file);
    }

    fn change_prefs(&self, before: &Prefs, after: &Prefs) {
        let mut prefs = self.prefs.borrow_mut();
        prefs.take_changes(before, after);
        self.archives.set_rar(&prefs.unrar, &prefs.rar);
        ssh::set_own(&prefs.servers);
        dav::set_trusted(&prefs.certificates);
        tuning::set(&prefs.tuning);
        drop(prefs);
        self.apply_preferences();
    }

    pub(super) fn show_settings(&self) {
        // The window would hide what the file says otherwise.
        self.reload_settings();
        let settings = self.current_settings();
        let shown = RefCell::new(Prefs::from(&settings));
        let apply = |settings: Settings, portable: Option<bool>| {
            let after = Prefs::from(&settings);
            self.change_prefs(&shown.replace(after.clone()), &after);
            match portable {
                Some(portable) => self.move_settings(portable),
                None => self.save_settings(),
            }
            self.check_when_due();
            self.settings_place()
        };
        settings_window::open(self.hwnd, &settings, &self.settings_place(), &apply);
    }

    fn settings_place(&self) -> Place {
        let file = self.settings.borrow().path().to_path_buf();
        let chosen = std::env::var_os("FERRUM_SETTINGS").is_none();
        let choice = chosen && profile_folder().is_some();
        Place {
            portable: choice.then(|| file.parent() == program_folder().as_deref()),
            file,
        }
    }

    /// Keeps the settings beside the program from now on, or in the profile.
    fn move_settings(&self, portable: bool) {
        if transfer::running() {
            self.save_settings();
            self.warn("The settings can be moved when all transfers have ended.");
            return;
        }
        let folder = if portable {
            program_folder()
        } else {
            profile_folder()
        };
        let Some(folder) = folder else {
            return;
        };
        let settings = self.current_settings();
        let moved = self
            .settings
            .borrow()
            .move_to(&folder, &settings, !portable);
        match moved {
            Ok(file) => {
                transfer::find_interrupted(self.hwnd, file.folder().join("jobs"));
                *self.settings.borrow_mut() = file;
                *self.on_disk.borrow_mut() = Prefs::from(&settings);
            }
            Err(error) => {
                self.save_settings();
                self.warn(&format!(
                    "The settings stay where they are. They could not be moved to\n{}\n\n{error}",
                    folder.shown()
                ));
            }
        }
    }

    /// The check at the start, if it is wanted and a day has passed.
    pub(super) fn check_when_due(&self) {
        let prefs = self.prefs.borrow();
        let due = prefs.update_check && update::is_due(unix_now(), prefs.update_checked);
        drop(prefs);
        if due {
            self.check_for_update(false);
        }
    }

    pub(super) fn check_for_update(&self, asked: bool) {
        if self.updating.get() {
            // The one that runs is then answered aloud.
            self.update_asked.set(self.update_asked.get() || asked);
            return;
        }
        self.update_asked.set(asked);
        self.updating.set(update_check::start(self.hwnd, asked));
    }

    pub(super) fn on_update_checked(&self, checked: Checked) {
        self.updating.set(false);
        let asked = checked.asked || self.update_asked.replace(false);
        if let Ok(latest) = &checked.latest {
            let mut prefs = self.prefs.borrow_mut();
            prefs.update_checked = unix_now();
            prefs.update_found = latest.map(|v| v.to_string()).unwrap_or_default();
            drop(prefs);
            self.apply_preferences();
        }
        if !asked {
            // The menu bar shows a newer version; being offline is no news.
            return;
        }
        match checked.latest {
            Ok(Some(version)) if version.is_newer() => self.show_update(),
            Ok(Some(_)) => self.inform(&format!(
                "You have the latest version, {}.",
                ferrum_core::VERSION
            )),
            Ok(None) => self.inform("No version has been published yet."),
            Err(why) => self.warn(&format!("Could not look for a newer version:\n{why}")),
        }
    }

    pub(super) fn show_update(&self) {
        let found = self.prefs.borrow().update_found.clone();
        let question = format!(
            "Version {found} is available. You have {}.\n\n\
             Open the page with its notes and download in your browser? \
             Nothing is downloaded or replaced by itself.",
            ferrum_core::VERSION
        );
        if self.confirm(&question, Weight::Plain) {
            let target = self.hwnd.0 as usize;
            shell::open(PathBuf::from(update::page()), move |message| {
                post_error(target, message)
            });
        }
    }
}
