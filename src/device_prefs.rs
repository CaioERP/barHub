//! Persisted known battery devices and hidden-item preferences.
//!
//! Stored as plain UTF-8 text at `%LOCALAPPDATA%\barHub\devices.txt`, one device per line:
//! `v1\t<hidden 0|1>\t<kind>\t<id>\t<name>`

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::model::{DeviceId, DeviceInfo, DeviceKind};

const FILE_NAME: &str = "devices.txt";
const FORMAT_VERSION: &str = "v1";

/// A previously seen device remembered across restarts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KnownDevice {
    pub id: DeviceId,
    pub kind: DeviceKind,
    pub name: String,
    pub hidden: bool,
}

impl KnownDevice {
    /// Convert this remembered entry into a `DeviceInfo` suitable for startup display
    /// before a reader has reported the live device again.
    pub fn to_device_info(&self) -> DeviceInfo {
        DeviceInfo {
            id: self.id.clone(),
            kind: self.kind,
            name: self.name.clone(),
            model: String::new(),
        }
    }
}

/// Persisted list of known battery devices and whether each is hidden from the bar.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Prefs {
    pub known: Vec<KnownDevice>,
}

impl Prefs {
    /// Load known devices from `dir/devices.txt`.
    ///
    /// Returns an empty `Prefs` when the file is missing or unreadable; corrupt or
    /// unknown-version lines are ignored without panicking.
    pub fn load(dir: &Path) -> Prefs {
        load_checked(dir).0
    }

    /// Persist known devices atomically to `dir/devices.txt` via a temporary file rename.
    pub fn save(&self, dir: &Path) -> io::Result<()> {
        fs::create_dir_all(dir)?;

        let mut content = String::new();
        for dev in &self.known {
            let hidden = if dev.hidden { '1' } else { '0' };
            let kind = kind_to_str(dev.kind);
            let id = sanitize_field(&dev.id.0);
            let name = sanitize_field(&dev.name);
            content.push_str(FORMAT_VERSION);
            content.push('\t');
            content.push(hidden);
            content.push('\t');
            content.push_str(kind);
            content.push('\t');
            content.push_str(&id);
            content.push('\t');
            content.push_str(&name);
            content.push('\n');
        }

        let target = prefs_path(dir);
        let tmp = dir.join(format!("{FILE_NAME}.tmp.{}", std::process::id()));
        fs::write(&tmp, content.as_bytes())?;
        if let Err(err) = fs::rename(&tmp, &target) {
            let _ = fs::remove_file(&tmp);
            return Err(err);
        }
        Ok(())
    }

    /// Record or update `info` in the known device list.
    ///
    /// Returns `true` if the device was newly added or its name/kind changed.
    pub fn remember(&mut self, info: &DeviceInfo) -> bool {
        let name = sanitize_field(&info.name);
        if let Some(existing) = self.known.iter_mut().find(|d| d.id == info.id) {
            if existing.name != name || existing.kind != info.kind {
                existing.name = name;
                existing.kind = info.kind;
                return true;
            }
            return false;
        }

        self.known.push(KnownDevice {
            id: info.id.clone(),
            kind: info.kind,
            name,
            hidden: false,
        });
        true
    }

    /// Set whether `id` is hidden from the taskbar strip.
    pub fn set_hidden(&mut self, id: &DeviceId, hidden: bool) {
        if let Some(existing) = self.known.iter_mut().find(|d| d.id == *id) {
            existing.hidden = hidden;
        }
    }

    /// Return whether `id` is currently marked hidden. Unknown devices default to `false`.
    pub fn is_hidden(&self, id: &DeviceId) -> bool {
        self.known
            .iter()
            .find(|d| d.id == *id)
            .is_some_and(|d| d.hidden)
    }
}

/// Load `dir/devices.txt`, also returning `true` if the existing file was corrupt or contained
/// ignored/duplicate lines and should be rewritten cleanly.
pub(crate) fn load_checked(dir: &Path) -> (Prefs, bool) {
    let path = prefs_path(dir);
    let bytes = match fs::read(&path) {
        Ok(b) => b,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return (Prefs::default(), false),
        Err(err) => {
            log::warn!("Failed to read device prefs {}: {err}", path.display());
            return (Prefs::default(), false);
        }
    };

    let Ok(text) = std::str::from_utf8(&bytes) else {
        log::warn!(
            "Device prefs {} is not valid UTF-8; ignoring and rewriting",
            path.display()
        );
        return (Prefs::default(), true);
    };

    parse_text(text)
}

fn parse_text(text: &str) -> (Prefs, bool) {
    let mut prefs = Prefs::default();
    let mut dirty = false;
    // Editors such as Notepad may save a UTF-8 BOM; it must not invalidate the first line.
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);

    for raw_line in text.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.trim().is_empty() {
            continue;
        }

        match parse_line(line) {
            Some(entry) => {
                if let Some(existing) = prefs.known.iter_mut().find(|d| d.id == entry.id) {
                    *existing = entry;
                    dirty = true;
                } else {
                    prefs.known.push(entry);
                }
            }
            None => {
                log::warn!("Ignoring invalid or unsupported device prefs line: {line:?}");
                dirty = true;
            }
        }
    }

    (prefs, dirty)
}

fn parse_line(line: &str) -> Option<KnownDevice> {
    let mut parts = line.split('\t');
    let version = parts.next()?;
    let hidden_str = parts.next()?;
    let kind_str = parts.next()?;
    let id_str = parts.next()?;
    let name_str = parts.next()?;
    if parts.next().is_some() {
        return None;
    }

    if version != FORMAT_VERSION {
        return None;
    }

    let hidden = match hidden_str {
        "0" => false,
        "1" => true,
        _ => return None,
    };

    let kind = str_to_kind(kind_str)?;
    if id_str.is_empty() {
        return None;
    }

    Some(KnownDevice {
        id: DeviceId::new(id_str),
        kind,
        name: sanitize_field(name_str),
        hidden,
    })
}

fn prefs_path(dir: &Path) -> PathBuf {
    dir.join(FILE_NAME)
}

fn sanitize_field(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '\t' | '\r' | '\n' => ' ',
            other => other,
        })
        .collect()
}

fn kind_to_str(kind: DeviceKind) -> &'static str {
    match kind {
        DeviceKind::Headset => "headset",
        DeviceKind::Mouse => "mouse",
        DeviceKind::Keyboard => "keyboard",
        DeviceKind::Other => "other",
    }
}

fn str_to_kind(s: &str) -> Option<DeviceKind> {
    match s {
        "headset" => Some(DeviceKind::Headset),
        "mouse" => Some(DeviceKind::Mouse),
        "keyboard" => Some(DeviceKind::Keyboard),
        "other" => Some(DeviceKind::Other),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let n = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "barhub-device-prefs-{label}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn info(id: &str, kind: DeviceKind, name: &str) -> DeviceInfo {
        DeviceInfo {
            id: DeviceId::new(id),
            kind,
            name: name.to_string(),
            model: String::new(),
        }
    }

    #[test]
    fn round_trip_saves_and_loads_all_kinds_and_hidden_flags() {
        let dir = temp_dir("roundtrip");
        let mut prefs = Prefs::default();
        assert!(prefs.remember(&info(
            "hid:mchose:291D:385D",
            DeviceKind::Headset,
            "MCHOSE V9 PRO"
        )));
        assert!(prefs.remember(&info(
            "hid:rapoo:24AE:1413",
            DeviceKind::Mouse,
            "Rapoo VT7"
        )));
        assert!(prefs.remember(&info(
            "bt:BTHENUM\\DEV_1",
            DeviceKind::Keyboard,
            "Keychron\tK2\nPro"
        )));
        assert!(prefs.remember(&info(
            "bt:BTHLE\\DEV_2",
            DeviceKind::Other,
            "Gamepad"
        )));
        prefs.set_hidden(&DeviceId::new("hid:rapoo:24AE:1413"), true);

        prefs.save(&dir).expect("first save");
        let loaded = Prefs::load(&dir);
        assert_eq!(loaded, prefs);
        assert_eq!(loaded.known[2].name, "Keychron K2 Pro");
        assert!(loaded.is_hidden(&DeviceId::new("hid:rapoo:24AE:1413")));
        assert!(!loaded.is_hidden(&DeviceId::new("hid:mchose:291D:385D")));

        // Second save overwrites existing devices.txt cleanly via temp rename.
        prefs.set_hidden(&DeviceId::new("hid:rapoo:24AE:1413"), false);
        prefs.save(&dir).expect("second save");
        let reloaded = Prefs::load(&dir);
        assert_eq!(reloaded, prefs);
        assert!(!reloaded.is_hidden(&DeviceId::new("hid:rapoo:24AE:1413")));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn utf8_bom_does_not_break_first_line() {
        let (prefs, _) = parse_text("\u{FEFF}v1\t1\tmouse\thid:rapoo:24AE:1413\tRapoo Gaming Device\n");
        assert_eq!(prefs.known.len(), 1);
        assert!(prefs.known[0].hidden);
    }

    #[test]
    fn load_missing_file_returns_empty_without_dirty() {
        let dir = temp_dir("missing");
        let (prefs, dirty) = load_checked(&dir);
        assert!(prefs.known.is_empty());
        assert!(!dirty);
    }

    #[test]
    fn load_skips_corrupt_lines_and_ignores_unknown_version() {
        let dir = temp_dir("corrupt");
        fs::create_dir_all(&dir).expect("mkdir");
        let raw = concat!(
            "v1\t0\theadset\thid:mchose:291D:385D\tMCHOSE V9 PRO\n",
            "v2\t0\tmouse\thid:rapoo:24AE:1413\tFuture Format\n",
            "v0\t0\tmouse\thid:rapoo:24AE:1414\tOld Format\n",
            "v1\t2\tmouse\thid:rapoo:24AE:1415\tBad Hidden\n",
            "v1\t0\ttoaster\thid:rapoo:24AE:1416\tBad Kind\n",
            "v1\t0\tmouse\t\tEmpty Id\n",
            "garbage line without tabs\n",
            "v1\t1\tmouse\thid:rapoo:24AE:1413\tRapoo VT7\tExtra\n",
            "\n",
            "v1\t1\tmouse\thid:rapoo:24AE:1413\tRapoo VT7\n",
        );
        fs::write(dir.join(FILE_NAME), raw).expect("write corrupt");

        let (prefs, dirty) = load_checked(&dir);
        assert!(dirty);
        assert_eq!(prefs.known.len(), 2);
        assert_eq!(prefs.known[0].id, DeviceId::new("hid:mchose:291D:385D"));
        assert!(!prefs.known[0].hidden);
        assert_eq!(prefs.known[1].id, DeviceId::new("hid:rapoo:24AE:1413"));
        assert!(prefs.known[1].hidden);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_invalid_utf8_returns_empty_and_marks_dirty() {
        let dir = temp_dir("invalid-utf8");
        fs::create_dir_all(&dir).expect("mkdir");
        fs::write(dir.join(FILE_NAME), [0xffu8, 0xfe, 0x00, 0x80]).expect("write binary");

        let (prefs, dirty) = load_checked(&dir);
        assert!(prefs.known.is_empty());
        assert!(dirty);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn remember_dedups_by_id_and_updates_name() {
        let mut prefs = Prefs::default();
        let id = DeviceId::new("hid:rapoo:24AE:1413");

        assert!(prefs.remember(&info("hid:rapoo:24AE:1413", DeviceKind::Mouse, "Rapoo")));
        assert!(!prefs.remember(&info("hid:rapoo:24AE:1413", DeviceKind::Mouse, "Rapoo")));
        assert_eq!(prefs.known.len(), 1);

        prefs.set_hidden(&id, true);
        assert!(prefs.is_hidden(&id));

        // Renaming returns true, does not duplicate, and keeps hidden flag.
        assert!(prefs.remember(&info(
            "hid:rapoo:24AE:1413",
            DeviceKind::Mouse,
            "Rapoo VT7"
        )));
        assert_eq!(prefs.known.len(), 1);
        assert_eq!(prefs.known[0].name, "Rapoo VT7");
        assert!(prefs.is_hidden(&id));

        // Repeating the updated name returns false.
        assert!(!prefs.remember(&info(
            "hid:rapoo:24AE:1413",
            DeviceKind::Mouse,
            "Rapoo VT7"
        )));
    }

    #[test]
    fn set_hidden_and_is_hidden_handle_known_and_unknown_ids() {
        let mut prefs = Prefs::default();
        let known_id = DeviceId::new("hid:mchose:291D:385D");
        let unknown_id = DeviceId::new("bt:unknown");

        assert!(!prefs.is_hidden(&unknown_id));
        prefs.set_hidden(&unknown_id, true);
        assert!(!prefs.is_hidden(&unknown_id));

        prefs.remember(&info("hid:mchose:291D:385D", DeviceKind::Headset, "Fone"));
        assert!(!prefs.is_hidden(&known_id));
        prefs.set_hidden(&known_id, true);
        assert!(prefs.is_hidden(&known_id));
        prefs.set_hidden(&known_id, false);
        assert!(!prefs.is_hidden(&known_id));
    }
}
