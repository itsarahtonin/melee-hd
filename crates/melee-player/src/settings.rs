//! The player's settings folder: the disc it plays, asked for once with a file picker and
//! remembered, the settings (`front`), and what the player writes: the saves (`saves/`), the
//! session recordings (`sessions/`), the replays (`replays/`, [`crate::recording`]), F12's
//! captures (`captures/`, [`crate::capture`]) and the log when there's no console
//! (`logs/melee-hd.log`, [`crate::console`]). Nothing is written beside the executable, which
//! may be somewhere read-only.
//! It's `%APPDATA%\melee-hd` on Windows, `~/Library/Application Support/melee-hd` on macOS and
//! `$XDG_CONFIG_HOME/melee-hd` or `~/.config/melee-hd` elsewhere (`melee-hd-dev` for a dev build,
//! [`crate::channel`]), or the folder `MELEE_HD_SETTINGS` names.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::channel::Channel;
use crate::restore::Pending;
use crate::text::Text;
use melee_data::disc::{Disc, DiscError, GAME_ID, REVISION};
use rfd::{FileDialog, MessageButtons, MessageDialog, MessageDialogResult, MessageLevel};

/// The file that keeps the disc's path.
const DISC: &str = "disc.txt";

/// The settings folder.
pub fn folder() -> PathBuf {
    folder_of(crate::channel::channel(), MAC, |name| {
        std::env::var_os(name)
    })
}

/// Whether this is macOS, whose programs keep their files under `~/Library` (Apple's file
/// system guide), not where XDG's variables point.
pub const MAC: bool = cfg!(target_os = "macos");

/// The settings folder of a build of `channel`, on macOS if `mac`, with `var` the environment:
/// the dev build's is `melee-hd-dev` (`channel`).
fn folder_of(channel: Channel, mac: bool, var: impl Fn(&str) -> Option<OsString>) -> PathBuf {
    let env_var = &crate::ext::brand().settings_env_var;
    if let Some(dir) = var(env_var) {
        return dir.into();
    }
    if mac {
        let home = var("HOME").map_or_else(|| PathBuf::from("."), PathBuf::from);
        return home
            .join("Library")
            .join("Application Support")
            .join(channel.folder());
    }
    let base = var("APPDATA")
        .or_else(|| var("XDG_CONFIG_HOME"))
        .map(PathBuf::from)
        .or_else(|| var("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join(channel.folder())
}

/// Cap for reading settings text files (`settings.txt`, `disc.txt`).
const MAX_SETTINGS_BYTES: u64 = 1024 * 1024;

/// Result of reading a settings file via nonblocking regular-file capped read.
pub enum ReadFile {
    Found(String),
    Missing,
    Error(String),
}

/// Reads a settings file nonblockingly (refusing Unix FIFOs and files over [`MAX_SETTINGS_BYTES`]),
/// distinguishing a missing file from a real I/O or UTF-8 decode failure and retrying transient
/// Windows sharing/lock violations during concurrent atomic rewrites.
pub fn read_checked(name: &str) -> ReadFile {
    let path = folder().join(name);
    for attempt in 0..4 {
        match crate::recordings::read_regular_capped(&path, MAX_SETTINGS_BYTES) {
            Ok(bytes) => {
                return match String::from_utf8(bytes) {
                    Ok(text) => ReadFile::Found(text),
                    Err(e) => ReadFile::Error(format!("{}: invalid UTF-8 ({e})", path.display())),
                };
            }
            Err(crate::recordings::ReadCappedError::Io(e))
                if e.kind() == std::io::ErrorKind::NotFound =>
            {
                return ReadFile::Missing;
            }
            Err(crate::recordings::ReadCappedError::Io(ref e))
                if is_transient_win_read_error(e) && attempt < 3 =>
            {
                std::thread::sleep(std::time::Duration::from_millis(20 << attempt));
            }
            Err(e) => return ReadFile::Error(format!("{}: {e}", path.display())),
        }
    }
    ReadFile::Error(format!("{}: read retries exhausted", path.display()))
}

fn is_transient_win_read_error(e: &std::io::Error) -> bool {
    #[cfg(windows)]
    {
        // Only retry Windows sharing/lock violations (ERROR_SHARING_VIOLATION=32,
        // ERROR_LOCK_VIOLATION=33), not permanent ACCESS_DENIED permission errors.
        matches!(e.raw_os_error(), Some(32 | 33))
    }
    #[cfg(not(windows))]
    {
        let _ = e;
        false
    }
}

/// A settings file's text; none when it's missing or unreadable (logging real read errors).
pub fn read(name: &str) -> Option<String> {
    match read_checked(name) {
        ReadFile::Found(text) => Some(text),
        ReadFile::Missing => None,
        ReadFile::Error(err) => {
            eprintln!("couldn't read settings file {name}: {err}");
            None
        }
    }
}

/// Writes a settings file, making the folder if need be; a failure is only logged.
pub fn write(name: &str, text: &str) {
    let folder = folder();
    if let Err(e) = std::fs::create_dir_all(&folder)
        .and_then(|()| melee_save::card::write_atomic(folder.join(name), text.as_bytes()))
    {
        eprintln!("couldn't keep {name} in {}: {e}", folder.display());
    }
}

/// Keeps `path` as the disc to play.
pub fn keep_disc(path: &str) {
    write(DISC, path);
}

/// Why a disc can't be played, in words for whoever picked it.
pub fn why(e: &DiscError) -> String {
    let wanted =
        format!("melee-hd plays NTSC version 1.02 (game ID {GAME_ID}, revision {REVISION})");
    match e {
        DiscError::WrongGame { game_id, revision } => match game_id.as_str() {
            GAME_ID => format!("it's Melee's NTSC version 1.0{revision}, and {wanted}."),
            "GALP01" => format!("it's Melee's PAL version, and {wanted}."),
            "GALJ01" => format!("it's Melee's Japanese version, and {wanted}."),
            _ => format!("it isn't Super Smash Bros. Melee (its game ID is {game_id})."),
        },
        DiscError::Nod(_) => format!("it isn't a disc image melee-hd can read ({e})."),
        DiscError::NKit => "it's an NKit image, which melee-hd plays once it's restored to a disc \
                            image: choose it with Change disc\u{2026} to restore it."
            .to_owned(),
        e => format!("{e}."),
    }
}

/// Whether melee-hd can play the disc image at `path` (`file` its name): [`Disc::open`]'s check,
/// and for an NKit image of Melee its restored disc, with the restore to run first when it hasn't
/// been, asked first ([`crate::restore`]). Why not, in words for whoever picked it; none when the
/// player said no to restoring it.
pub fn playable(path: &Path, file: &str) -> Result<Option<Pending>, Option<String>> {
    playable_for(None, path, file)
}

/// [`playable`], parenting any confirmation dialog to `parent` so fullscreen windows never hide it.
pub fn playable_for(
    parent: Option<&winit::window::Window>,
    path: &Path,
    file: &str,
) -> Result<Option<Pending>, Option<String>> {
    match Disc::open(path) {
        Ok(_) => Ok(None),
        Err(DiscError::NKit) => crate::restore::prepare_for(parent, path, file),
        Err(e) => Err(Some(why(&e))),
    }
}

/// Shows an error in a message box.
pub fn error_box(text: &str) {
    error_box_for(None, text);
}

/// Shows an error in a message box parented to `parent` when a window exists so fullscreen windows
/// never obscure it.
pub fn error_box_for(parent: Option<&winit::window::Window>, text: &str) {
    let mut dialog = MessageDialog::new()
        .set_level(MessageLevel::Error)
        .set_title(&crate::ext::brand().name)
        .set_description(text)
        .set_buttons(MessageButtons::Ok);
    if let Some(p) = parent {
        dialog = dialog.set_parent(p);
    }
    dialog.show();
}

/// What the first launch's word came to.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Welcome {
    Browse,
    Quit,
    /// It couldn't be shown (zenity missing on Linux): browse, and quit if that's cancelled.
    Unshown,
}

/// The first launch's word on what melee-hd needs, after `note` if any.
fn welcome(note: &str) -> Welcome {
    let browse = Text::Browse.get();
    let result = MessageDialog::new()
        .set_level(MessageLevel::Info)
        .set_title(&crate::ext::brand().name)
        .set_description(Text::Welcome.with(&[
            ("note", &note),
            ("game_id", &GAME_ID),
            ("revision", &REVISION),
        ]))
        .set_buttons(MessageButtons::OkCancelCustom(
            browse.to_owned(),
            Text::Quit.get().to_owned(),
        ))
        .show();
    // On Linux the dialog is zenity's, whose Quit answers Custom: plain Cancel means zenity
    // couldn't run, so go on to the disc picker (the desktop's portal) rather than quit unasked.
    if matches!(result, MessageDialogResult::Ok)
        || matches!(&result, MessageDialogResult::Custom(s) if s == browse)
    {
        Welcome::Browse
    } else if cfg!(target_os = "linux") && matches!(result, MessageDialogResult::Cancel) {
        Welcome::Unshown
    } else {
        Welcome::Quit
    }
}

/// The disc to play when neither `--disc` nor `SSBM_DISC` names one: the one remembered, or
/// one asked for and then remembered, with the restore to run first for an NKit image the
/// player said yes to restoring ([`playable`]). None when asked and quit instead.
pub fn disc() -> Option<(String, Option<Pending>)> {
    let saved = read(DISC)
        .map(|s| PathBuf::from(s.trim_end_matches(['\r', '\n'])))
        .filter(|p| !p.as_os_str().is_empty());
    let mut note = String::new();
    if let Some(p) = &saved {
        match playable(p, &file_name(p)) {
            Ok(restore) => return Some((p.to_string_lossy().into_owned(), restore)),
            Err(None) => {}
            Err(Some(reason)) => {
                let reason = if p.exists() {
                    reason
                } else {
                    Text::FileGone.get().to_owned()
                };
                note = Text::CantPlayKept
                    .with(&[("path", &p.display()), ("why", &capitalized(&reason))]);
            }
        }
    }
    loop {
        let welcomed = welcome(&note);
        if welcomed == Welcome::Quit {
            return None;
        }
        let Some(path) = FileDialog::new()
            .set_title(Text::DiscTitle.get())
            .add_filter(
                Text::DiscImages.get(),
                &["iso", "gcm", "rvz", "ciso", "gcz", "wia", "wbfs", "nfs"],
            )
            .add_filter(Text::AllFiles.get(), &["*"])
            .pick_file()
        else {
            // With no word shown, a cancelled picker is the only way to say quit.
            if welcomed == Welcome::Unshown {
                eprintln!(
                    "melee-hd needs a disc image of Melee: run it with --disc FILE, or install \
                     zenity for its dialogs"
                );
                return None;
            }
            continue;
        };
        let Some(path_utf8) = path.to_str() else {
            note = Text::CantPlayPicked.with(&[
                ("file", &file_name(&path)),
                ("why", &"Its path is not valid UTF-8."),
            ]);
            continue;
        };
        match playable(&path, &file_name(&path)) {
            Ok(restore) => {
                write(DISC, path_utf8);
                return Some((path_utf8.to_owned(), restore));
            }
            Err(None) => note.clear(),
            Err(Some(reason)) => {
                note = Text::CantPlayPicked
                    .with(&[("file", &file_name(&path)), ("why", &capitalized(&reason))])
            }
        }
    }
}

fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

pub fn capitalized(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map_or_else(String::new, |f| f.to_uppercase().chain(c).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channel::env;

    #[test]
    fn a_wrong_disc_is_explained() {
        let wrong = |game_id: &str, revision| {
            capitalized(&why(&DiscError::WrongGame {
                game_id: game_id.to_owned(),
                revision,
            }))
        };
        assert_eq!(
            wrong("GALE01", 0),
            "It's Melee's NTSC version 1.00, and melee-hd plays NTSC version 1.02 (game ID GALE01, revision 2)."
        );
        assert!(wrong("GALP01", 0).starts_with("It's Melee's PAL version"));
        assert_eq!(
            wrong("GMSE01", 0),
            "It isn't Super Smash Bros. Melee (its game ID is GMSE01)."
        );
    }

    #[test]
    fn a_dev_build_keeps_its_own_settings() {
        let windows = env(&[("APPDATA", "AD"), ("HOME", "H")]);
        let elsewhere = env(&[("HOME", "H")]);
        let xdg = env(&[("XDG_CONFIG_HOME", "X")]);
        let base = |b: &str, f: &str| Path::new(b).join(f);
        assert_eq!(
            folder_of(Channel::Stable, false, &windows),
            base("AD", "melee-hd")
        );
        assert_eq!(
            folder_of(Channel::Local, false, &windows),
            base("AD", "melee-hd")
        );
        assert_eq!(
            folder_of(Channel::Dev, false, &windows),
            base("AD", "melee-hd-dev")
        );
        assert_eq!(
            folder_of(Channel::Dev, false, &xdg),
            base("X", "melee-hd-dev")
        );
        assert_eq!(
            folder_of(Channel::Dev, false, &elsewhere),
            Path::new("H").join(".config").join("melee-hd-dev")
        );
        assert_eq!(
            folder_of(Channel::Local, false, &elsewhere),
            Path::new("H").join(".config").join("melee-hd")
        );
        // MELEE_HD_SETTINGS wins in every channel.
        let named = env(&[("MELEE_HD_SETTINGS", "S"), ("APPDATA", "AD")]);
        for c in [Channel::Stable, Channel::Dev, Channel::Local] {
            assert_eq!(folder_of(c, false, &named), PathBuf::from("S"));
            assert_eq!(folder_of(c, true, &named), PathBuf::from("S"));
        }
    }

    /// macOS keeps them in `~/Library/Application Support`, whatever XDG's variables say.
    #[test]
    fn macos_keeps_settings_in_application_support() {
        let support = |f: &str| {
            Path::new("H")
                .join("Library")
                .join("Application Support")
                .join(f)
        };
        let xdg = env(&[("HOME", "H"), ("XDG_CONFIG_HOME", "X")]);
        assert_eq!(folder_of(Channel::Stable, true, &xdg), support("melee-hd"));
        assert_eq!(folder_of(Channel::Dev, true, &xdg), support("melee-hd-dev"));
        assert_eq!(folder_of(Channel::Local, true, &xdg), support("melee-hd"));
    }
}
