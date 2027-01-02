//! Pin one native output for the authenticated request. Never interpret assistant text as a path.
use serde_json::Value;
use std::fs::File;
use std::io::{Read, Seek};
use std::path::{Path, PathBuf};

const LIMIT: u64 = 16 * 1024 * 1024;
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";

pub fn observe(last: &mut Option<String>, item: &Value) {
    if item["type"] == "imageGeneration"
        && item["status"] == "completed"
        && item["failure"].is_null()
    {
        if let Some(path) = item["savedPath"].as_str() {
            *last = Some(path.into());
        }
    }
}

fn pin(home: &Path, thread: &str, path: &Path) -> Option<File> {
    if thread.is_empty()
        || !thread
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return None;
    }
    let root = home.join("generated_images");
    let dir = root.join(thread);
    if path.parent()? != dir
        || path.extension()? != "png"
        || root.is_symlink()
        || dir.is_symlink()
        || path.is_symlink()
    {
        return None;
    }
    let mut options = File::options();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let mut file = options.open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || !(45..=LIMIT).contains(&meta.len()) {
        return None;
    }
    #[cfg(unix)]
    if std::os::unix::fs::MetadataExt::nlink(&meta) != 1 {
        return None;
    }
    let mut signature = [0; 8];
    file.read_exact(&mut signature).ok()?;
    file.rewind().ok()?;
    (signature == PNG).then_some(file)
}

pub fn publish(thread: &str, path: &str, answer: &mut String) {
    let Some(request) = super::current().filter(|r| r.images) else {
        return;
    };
    let home = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| crate::persistence::paths::home().join(".codex"));
    let Some(file) = pin(&home, thread, Path::new(path)) else {
        return;
    };
    let mut state = request.state.lock().unwrap_or_else(|e| e.into_inner());
    if state.done || state.until <= std::time::Instant::now() || state.image.is_some() {
        return;
    }
    state.image = Some(file);
    *answer = answer.replace(path, "");
    answer.push_str("\n[[routewise-png]]");
}

pub(super) fn read(file: File) -> Option<Vec<u8>> {
    let mut data = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut data).ok()?;
    (data.len() <= LIMIT as usize && data.starts_with(PNG)).then_some(data)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_wrong_thread_aliases_and_invalid_files() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("generated_images/t");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.png");
        let open = |thread| pin(home.path(), thread, &path);
        std::fs::write(&path, [0; 64]).unwrap();
        assert!(open("t").is_none());
        let data = [PNG, &[0; 56]].concat();
        std::fs::write(&path, &data).unwrap();
        assert!(open("other").is_none() && open("../t").is_none());
        let pinned = open("t").unwrap();
        let moved = dir.join("moved.png");
        std::fs::rename(&path, &moved).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&moved, &path).unwrap();
            assert!(open("t").is_none());
            std::fs::remove_file(&path).unwrap();
        }
        std::fs::write(&path, &data).unwrap();
        File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(LIMIT + 1)
            .unwrap();
        assert!(open("t").is_none());
        assert_eq!(read(pinned).unwrap(), data);
    }
}
