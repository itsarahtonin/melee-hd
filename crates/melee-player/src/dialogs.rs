//! The settings panel's dialogs ([`crate::front`]): the file pickers and the confirmations of
//! what restarts Melee, worded as Sarah approved them (2026-10-28).

use std::path::Path;

use rfd::{FileDialog, MessageButtons, MessageDialog, MessageDialogResult, MessageLevel};
use winit::window::Window;

use crate::saves;
use crate::text::Text;

fn with_parent(dialog: FileDialog, parent: Option<&Window>) -> FileDialog {
    match parent {
        Some(p) => dialog.set_parent(p),
        None => dialog,
    }
}

/// Asks `question` with a button `yes` and Cancel, parented to `parent` when a window exists so
/// fullscreen windows never obscure the dialog: whether `yes` was pressed.
pub fn confirm_for(parent: Option<&Window>, question: &str, yes: &str) -> bool {
    let mut dialog = MessageDialog::new()
        .set_level(MessageLevel::Warning)
        .set_title(&crate::ext::brand().name)
        .set_description(question)
        .set_buttons(MessageButtons::OkCancelCustom(
            yes.to_owned(),
            Text::Cancel.get().to_owned(),
        ));
    if let Some(p) = parent {
        dialog = dialog.set_parent(p);
    }
    let r = dialog.show();
    matches!(r, MessageDialogResult::Ok) || matches!(&r, MessageDialogResult::Custom(s) if s == yes)
}

/// "Change folder…" in the Recordings tab: a folder picked, starting from `from`.
pub fn recordings_folder(parent: Option<&Window>, from: &Path) -> Option<std::path::PathBuf> {
    with_parent(
        FileDialog::new()
            .set_title(Text::RecordingsFolderTitle.get())
            .set_directory(from),
        parent,
    )
    .pick_folder()
}

/// "Choose folder…" for saved replays: the folder matches' replays go to, starting from `from`
/// (or the default replays folder when empty).
pub fn replays_folder(parent: Option<&Window>, from: &str) -> Option<std::path::PathBuf> {
    let start = if from.is_empty() {
        crate::recording::default_dir()
    } else {
        std::path::PathBuf::from(from)
    };
    let mut dialog = with_parent(
        FileDialog::new().set_title(Text::ReplaysFolderTitle.get()),
        parent,
    );
    if start.exists() {
        dialog = dialog.set_directory(&start);
    }
    dialog.pick_folder()
}

/// The Screen filter's "Choose folder…": the folder its presets are listed from, starting
/// from `from` (or the system's own start, with none).
pub fn preset_folder(parent: Option<&Window>, from: &str) -> Option<std::path::PathBuf> {
    let dialog = with_parent(
        FileDialog::new().set_title(Text::PresetFolderTitle.get()),
        parent,
    );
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

/// A validated save or card image picked by the user, awaiting in-panel confirmation before
/// replacing the active save folder and restarting Melee.
pub struct PendingImport {
    pub import: saves::Import,
    pub question: String,
}

/// "Import a save…": picks and validates a save or card image, returning it with its confirmation
/// prompt for the settings panel to confirm in-panel.
pub fn pick_import(parent: Option<&Window>) -> Option<PendingImport> {
    let path = with_parent(
        FileDialog::new()
            .set_title(Text::ImportTitle.get())
            .add_filter(Text::ImportFilter.get(), &["gci", "raw", "card", "gcp"])
            .add_filter(Text::AllFiles.get(), &["*"]),
        parent,
    )
    .pick_file()?;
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
            crate::settings::error_box_for(
                parent,
                &Text::ImportNoSave.with(&[("file", &file), ("why", &why)]),
            );
            return None;
        }
    };
    let n = import.snapshots();
    let question = match n {
        0 => Text::ImportQuestion,
        1 => Text::ImportQuestionSnapshot,
        _ => Text::ImportQuestionSnapshots,
    }
    .with(&[("file", &file), ("n", &n)]);
    Some(PendingImport { import, question })
}

/// Completes a confirmed save import, backing up the old save files and writing `import`.
pub fn finish_import(parent: Option<&Window>, save_dir: &Path, import: &saves::Import) -> bool {
    match saves::replace(save_dir, import) {
        Ok(()) => true,
        Err(e) => {
            crate::settings::error_box_for(parent, &Text::ImportFailed.with(&[("error", &e)]));
            false
        }
    }
}

/// "Export the save…": the save as a `.gci`, or the whole card as a raw image (`.raw`), as the
/// name picked ends. What happened, for the panel.
pub fn export(parent: Option<&Window>, save_dir: &Path) -> Option<String> {
    let path = with_parent(
        FileDialog::new()
            .set_title(Text::ExportTitle.get())
            .set_file_name(saves::SAVE_FILE)
            .add_filter(Text::ExportGci.get(), &["gci"])
            .add_filter(Text::ExportRaw.get(), &["raw"]),
        parent,
    )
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
            crate::settings::error_box_for(parent, &Text::ExportFailed.with(&[("error", &e)]));
            None
        }
    }
}

/// Completes a confirmed "Unlock everything…", editing the save and backing up the old files.
pub fn finish_unlock_all(parent: Option<&Window>, save_dir: &Path) -> bool {
    let now = (crate::power::power_on_clock() / melee_sim::audio::clock::TB_HZ) as u32;
    match saves::unlock_all(save_dir, now) {
        Ok(()) => true,
        Err(e) => {
            crate::settings::error_box_for(parent, &Text::UnlockFailed.with(&[("error", &e)]));
            false
        }
    }
}

/// What "Change disc…" came to after picking and checking a disc image.
pub enum Change {
    /// The disc at this path, ready for in-panel confirmation before keeping and restarting Melee.
    To(String),
    /// The NKit image at this path, to restore first ([`crate::restore::Pending::run`]), then
    /// to confirm in-panel.
    Restore(String, crate::restore::Pending),
}

/// "Change disc…": a disc image picked and checked; returns [`Change::To`] for in-panel
/// confirmation or [`Change::Restore`] for an NKit image to restore first.
pub fn pick_change_disc(parent: Option<&Window>) -> Option<Change> {
    let path = with_parent(
        FileDialog::new()
            .set_title(Text::DiscTitle.get())
            .add_filter(
                Text::DiscImages.get(),
                &["iso", "gcm", "rvz", "ciso", "gcz", "wia", "wbfs", "nfs"],
            )
            .add_filter(Text::AllFiles.get(), &["*"]),
        parent,
    )
    .pick_file()?;
    let file = name(&path);
    let Some(p) = path.to_str().map(str::to_owned) else {
        crate::settings::error_box_for(
            parent,
            &Text::CantPlay.with(&[("file", &file), ("why", &"Its path is not valid UTF-8.")]),
        );
        return None;
    };
    match crate::settings::playable_for(parent, &path, &file) {
        Ok(None) => Some(Change::To(p)),
        Ok(Some(restore)) => Some(Change::Restore(p, restore)),
        Err(None) => None,
        Err(Some(reason)) => {
            crate::settings::error_box_for(
                parent,
                &Text::CantPlay.with(&[
                    ("file", &file),
                    ("why", &crate::settings::capitalized(&reason)),
                ]),
            );
            None
        }
    }
}

/// Confirmation question for changing the disc to `path`.
pub fn change_disc_question(path: &str) -> String {
    let file = name(Path::new(path));
    Text::ChangeDiscQuestion.with(&[("file", &file)])
}
