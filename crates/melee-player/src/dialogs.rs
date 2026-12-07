//! The settings panel's dialogs ([`crate::front`]): the file pickers and the confirmations of
//! what restarts Melee, worded as Sarah approved them (2026-10-28).

use std::path::Path;

use rfd::{FileDialog, MessageButtons, MessageDialog, MessageDialogResult, MessageLevel};

use crate::saves;
use crate::text::Text;

/// Asks `question` with a button `yes` and Cancel: whether `yes` was pressed.
pub fn confirm(question: &str, yes: &str) -> bool {
    let r = MessageDialog::new()
        .set_level(MessageLevel::Warning)
        .set_title("melee-hd")
        .set_description(question)
        .set_buttons(MessageButtons::OkCancelCustom(
            yes.to_owned(),
            Text::Cancel.get().to_owned(),
        ))
        .show();
    matches!(r, MessageDialogResult::Ok) || matches!(&r, MessageDialogResult::Custom(s) if s == yes)
}

/// "Change folder…" in the Recordings tab: a folder picked, starting from `from`.
pub fn recordings_folder(from: &Path) -> Option<std::path::PathBuf> {
    FileDialog::new()
        .set_title(Text::RecordingsFolderTitle.get())
        .set_directory(from)
        .pick_folder()
}

/// "Choose folder…" for saved replays: the folder matches' replays go to, starting from `from`
/// (or the default replays folder when empty).
pub fn replays_folder(from: &str) -> Option<std::path::PathBuf> {
    let start = if from.is_empty() {
        crate::recording::default_dir()
    } else {
        std::path::PathBuf::from(from)
    };
    let mut dialog = FileDialog::new().set_title(Text::ReplaysFolderTitle.get());
    if start.exists() {
        dialog = dialog.set_directory(&start);
    }
    dialog.pick_folder()
}

/// The Screen filter's "Choose folder…": the folder its presets are listed from, starting
/// from `from` (or the system's own start, with none).
pub fn preset_folder(from: &str) -> Option<std::path::PathBuf> {
    let dialog = FileDialog::new().set_title(Text::PresetFolderTitle.get());
    let dialog = if from.is_empty() {
        dialog
    } else {
        dialog.set_directory(from)
    };
    dialog.pick_folder()
}

/// A file's name, for what the dialogs say.
fn name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

/// "Import a save…": a save or a card image picked, judged, confirmed and brought into the
/// saves folder, the old files kept in the backups. Whether it was (Melee restarts to load
/// it).
pub fn import(save_dir: &Path) -> bool {
    let Some(path) = FileDialog::new()
        .set_title(Text::ImportTitle.get())
        .add_filter(Text::ImportFilter.get(), &["gci", "raw", "card", "gcp"])
        .add_filter(Text::AllFiles.get(), &["*"])
        .pick_file()
    else {
        return false;
    };
    let file = name(&path);
    // Largest GameCube memory card is 2043 blocks (16 MiB); refuse oversized files before reading
    // so selecting a disc image under "All files" cannot freeze or exhaust memory on the UI thread.
    const MAX_SAVE_IMPORT_BYTES: u64 = 16 << 20;
    let found = crate::recordings::read_regular_capped(&path, MAX_SAVE_IMPORT_BYTES)
        .map_err(|e| match e {
            crate::recordings::ReadCappedError::Io(io) => io.to_string(),
            crate::recordings::ReadCappedError::NotRegular => "it's not a regular file".to_owned(),
            crate::recordings::ReadCappedError::TooLarge(_) => {
                "it's too large to be a GameCube save or memory card (over 16 MiB)".to_owned()
            }
        })
        .and_then(|b| saves::import(&b));
    let import = match found {
        Ok(i) => i,
        Err(why) => {
            crate::settings::error_box(&Text::ImportNoSave.with(&[("file", &file), ("why", &why)]));
            return false;
        }
    };
    let n = import.snapshots();
    let question = match n {
        0 => Text::ImportQuestion,
        1 => Text::ImportQuestionSnapshot,
        _ => Text::ImportQuestionSnapshots,
    }
    .with(&[("file", &file), ("n", &n)]);
    if !confirm(&question, Text::ImportAndRestart.get()) {
        return false;
    }
    match saves::replace(save_dir, &import) {
        Ok(()) => true,
        Err(e) => {
            crate::settings::error_box(&Text::ImportFailed.with(&[("error", &e)]));
            false
        }
    }
}

/// "Export the save…": the save as a `.gci`, or the whole card as a raw image (`.raw`), as the
/// name picked ends. What happened, for the panel.
pub fn export(save_dir: &Path) -> Option<String> {
    let path = FileDialog::new()
        .set_title(Text::ExportTitle.get())
        .set_file_name(saves::SAVE_FILE)
        .add_filter(Text::ExportGci.get(), &["gci"])
        .add_filter(Text::ExportRaw.get(), &["raw"])
        .save_file()?;
    let raw = path
        .extension()
        .is_some_and(|x| x.eq_ignore_ascii_case("raw") || x.eq_ignore_ascii_case("card"));
    let bytes = if raw {
        Some(saves::export_raw(save_dir))
    } else {
        saves::export_gci(save_dir)
    };
    let r = match bytes {
        Some(b) => melee_save::card::write_atomic(&path, &b).map_err(|e| e.to_string()),
        None => Err(Text::ExportNoSave.get().to_owned()),
    };
    match r {
        Ok(()) => Some(Text::Exported.with(&[("path", &path.display())])),
        Err(e) => {
            crate::settings::error_box(&Text::ExportFailed.with(&[("error", &e)]));
            None
        }
    }
}

/// "Unlock everything…": confirmed, the save edited (`unlock::unlock_all`), the old kept in
/// the backups. Whether it was (Melee restarts to load it).
pub fn unlock_all(save_dir: &Path) -> bool {
    if !confirm(Text::UnlockQuestion.get(), Text::UnlockAndRestart.get()) {
        return false;
    }
    let now = (crate::power::power_on_clock() / melee_sim::audio::clock::TB_HZ) as u32;
    match saves::unlock_all(save_dir, now) {
        Ok(()) => true,
        Err(e) => {
            crate::settings::error_box(&Text::UnlockFailed.with(&[("error", &e)]));
            false
        }
    }
}

/// What "Change disc…" came to.
pub enum Change {
    /// The disc at this path, confirmed and kept (Melee restarts with it).
    To(String),
    /// The NKit image at this path, to restore first ([`crate::restore::Pending::run`]), then
    /// to confirm ([`confirm_change`]).
    Restore(String, crate::restore::Pending),
}

/// "Change disc…": a disc image picked, checked and confirmed, then kept as the disc to play;
/// or an NKit image to restore first.
pub fn change_disc() -> Option<Change> {
    let path = FileDialog::new()
        .set_title(Text::DiscTitle.get())
        .add_filter(
            Text::DiscImages.get(),
            &["iso", "gcm", "rvz", "ciso", "gcz", "wia", "wbfs", "nfs"],
        )
        .add_filter(Text::AllFiles.get(), &["*"])
        .pick_file()?;
    let file = name(&path);
    let Some(p) = path.to_str().map(str::to_owned) else {
        crate::settings::error_box(
            &Text::CantPlay.with(&[("file", &file), ("why", &"Its path is not valid UTF-8.")]),
        );
        return None;
    };
    match crate::settings::playable(&path, &file) {
        Ok(None) => {}
        Ok(Some(restore)) => return Some(Change::Restore(p, restore)),
        Err(None) => return None,
        Err(Some(reason)) => {
            crate::settings::error_box(&Text::CantPlay.with(&[
                ("file", &file),
                ("why", &crate::settings::capitalized(&reason)),
            ]));
            return None;
        }
    }
    confirm_change(&p).then_some(Change::To(p))
}

/// Confirms changing the disc to the one at `path`, and keeps it as the disc to play if so.
pub fn confirm_change(path: &str) -> bool {
    let file = name(Path::new(path));
    if !confirm(
        &Text::ChangeDiscQuestion.with(&[("file", &file)]),
        Text::ChangeAndRestart.get(),
    ) {
        return false;
    }
    crate::settings::keep_disc(path);
    true
}
