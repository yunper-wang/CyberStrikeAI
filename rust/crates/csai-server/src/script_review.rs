use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

const MAX_SCRIPT_BYTES: u64 = 256 * 1024;
const PINNED_RETENTION_SECONDS: u64 = 60 * 60;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ScriptSnapshot {
    pub applicable: bool,
    pub complete: bool,
    pub problem: String,
    pub path: String,
    pub sha256: String,
    pub size: usize,
    pub content: String,
    pub start: usize,
    pub end: usize,
    pub root: String,
}

#[derive(Debug, Clone)]
struct Word {
    text: String,
    start: usize,
    end: usize,
}

pub fn capture(command: &str, cwd: &str, root: &Path) -> ScriptSnapshot {
    let mut snapshot = ScriptSnapshot {
        complete: true,
        ..Default::default()
    };
    let words = match parse_words(command) {
        Ok(words) => words,
        Err(problem) => {
            snapshot.applicable = true;
            snapshot.complete = false;
            snapshot.problem = problem;
            return snapshot;
        }
    };
    if words.is_empty() {
        return snapshot;
    }
    let mut index = 0;
    while index < words.len() && words[index].text.contains('=') {
        index += 1;
    }
    if index >= words.len() {
        return snapshot;
    }
    while index < words.len() {
        let wrapper = base_name(&words[index].text);
        if matches!(wrapper.as_str(), "sudo" | "doas") {
            snapshot.applicable = true;
            snapshot.complete = false;
            snapshot.problem = "提权包装命令需要人工审查脚本与执行环境".into();
            return snapshot;
        }
        if !matches!(wrapper.as_str(), "env" | "command" | "exec" | "nohup") {
            break;
        }
        index += 1;
        while index < words.len()
            && (words[index].text.contains('=')
                || words[index].text == "--"
                || words[index].text == "-i")
        {
            index += 1;
        }
        if index >= words.len() || words[index].text.starts_with('-') {
            snapshot.applicable = true;
            snapshot.complete = false;
            snapshot.problem = "无法完整静态解析命令包装参数".into();
            return snapshot;
        }
    }
    if index >= words.len() {
        return snapshot;
    }
    let name = base_name(&words[index].text);
    let mut script = words[index].clone();
    if is_interpreter(&name) || matches!(name.as_str(), "source" | ".") {
        snapshot.applicable = true;
        index += 1;
        while index < words.len() && words[index].text.starts_with('-') {
            if matches!(words[index].text.as_str(), "-c" | "-m" | "-") {
                snapshot.complete = false;
                snapshot.problem = "内联代码或模块执行需人工检查完整命令".into();
                return snapshot;
            }
            index += 1;
        }
        if index >= words.len() {
            snapshot.complete = false;
            snapshot.problem = "脚本路径缺失".into();
            return snapshot;
        }
        script = words[index].clone();
    } else if !script.text.contains('/') && !script.text.contains('\\') {
        return snapshot;
    } else {
        snapshot.applicable = true;
    }

    let root = match fs::canonicalize(root) {
        Ok(path) => path,
        Err(_) => {
            snapshot.complete = false;
            snapshot.problem = "无法打开沙箱工作区".into();
            return snapshot;
        }
    };
    let requested_cwd = if cwd.trim().is_empty() {
        root.clone()
    } else {
        let candidate = Path::new(cwd.trim());
        if candidate.is_absolute() {
            candidate.to_path_buf()
        } else {
            root.join(candidate)
        }
    };
    let resolved_cwd = match fs::canonicalize(&requested_cwd) {
        Ok(path) if path.is_dir() && path.starts_with(&root) => path,
        _ => {
            snapshot.complete = false;
            snapshot.problem = "脚本工作目录无效或超出工作区".into();
            return snapshot;
        }
    };
    let requested_script = Path::new(&script.text);
    let resolved_script = if requested_script.is_absolute() {
        requested_script.to_path_buf()
    } else {
        resolved_cwd.join(requested_script)
    };
    let resolved_script = match fs::canonicalize(&resolved_script) {
        Ok(path) if path.is_file() && path.starts_with(&root) => path,
        _ => {
            snapshot.complete = false;
            snapshot.problem = "无法读取脚本或脚本超出工作区".into();
            return snapshot;
        }
    };
    match fs::metadata(&resolved_script) {
        Ok(metadata) if metadata.is_file() && metadata.len() <= MAX_SCRIPT_BYTES => metadata,
        _ => {
            snapshot.complete = false;
            snapshot.problem = "脚本不是普通文件或超过 256 KiB".into();
            return snapshot;
        }
    };
    let data = match fs::read(&resolved_script) {
        Ok(data) => data,
        Err(_) => {
            snapshot.complete = false;
            snapshot.problem = "脚本读取失败".into();
            return snapshot;
        }
    };
    if data.len() as u64 > MAX_SCRIPT_BYTES {
        snapshot.complete = false;
        snapshot.problem = "脚本超过 256 KiB".into();
        return snapshot;
    }
    if data.contains(&0) || std::str::from_utf8(&data).is_err() {
        snapshot.complete = false;
        snapshot.problem = "二进制文件不能作为脚本审查".into();
        return snapshot;
    }
    snapshot.path = resolved_script.to_string_lossy().into_owned();
    snapshot.root = root.to_string_lossy().into_owned();
    snapshot.sha256 = hex::encode(Sha256::digest(&data));
    snapshot.size = data.len();
    snapshot.content = String::from_utf8_lossy(&data).into_owned();
    snapshot.start = script.start;
    snapshot.end = script.end;
    snapshot
}

pub fn pin(snapshot: &ScriptSnapshot, command: &str) -> Result<String, String> {
    if !snapshot.applicable || !snapshot.complete || snapshot.path.is_empty() {
        return Ok(command.to_owned());
    }
    if snapshot.end > command.len()
        || snapshot.start >= snapshot.end
        || !command.is_char_boundary(snapshot.start)
        || !command.is_char_boundary(snapshot.end)
    {
        return Err("脚本快照与当前命令不一致，请重新发起审批".into());
    }
    let path = PathBuf::from(&snapshot.path);
    let root = PathBuf::from(&snapshot.root);
    if !root.as_os_str().is_empty() && !path.starts_with(&root) {
        return Err("脚本路径超出审批工作区".into());
    }
    let data = fs::read(&path).map_err(|_| "脚本在审批期间不可读取，请重新发起审批".to_owned())?;
    if hex::encode(Sha256::digest(&data)) != snapshot.sha256 {
        return Err("脚本在审批期间已改变，请重新发起审批".into());
    }
    let directory = path.parent().ok_or_else(|| "脚本目录无效".to_owned())?;
    prune_pinned_scripts(directory);
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .map(|value| format!(".{value}"))
        .unwrap_or_default();
    let pinned = directory.join(format!(".csai-approved-{}{}", Uuid::new_v4(), extension));
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o500);
    }
    let mut file = options
        .open(&pinned)
        .map_err(|error| format!("无法创建脚本固定副本：{error}"))?;
    if let Err(error) = file
        .write_all(snapshot.content.as_bytes())
        .and_then(|_| file.sync_all())
    {
        let _ = fs::remove_file(&pinned);
        return Err(format!("无法写入脚本固定副本：{error}"));
    }
    let quoted = format!("'{}'", pinned.to_string_lossy().replace('\'', "'\\''"));
    Ok(format!(
        "{}{}{}",
        &command[..snapshot.start],
        quoted,
        &command[snapshot.end..]
    ))
}

fn prune_pinned_scripts(directory: &Path) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    let cutoff = SystemTime::now()
        .checked_sub(Duration::from_secs(PINNED_RETENTION_SECONDS))
        .unwrap_or(SystemTime::UNIX_EPOCH);
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with(".csai-approved-") {
            continue;
        }
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if metadata.is_file() && metadata.modified().is_ok_and(|modified| modified < cutoff) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn parse_words(command: &str) -> Result<Vec<Word>, String> {
    let mut words = Vec::new();
    let mut buffer = Vec::new();
    let mut start = None;
    let mut quote = None;
    let mut escape = false;
    for (index, byte) in command.bytes().enumerate() {
        if start.is_none() && byte != b' ' && byte != b'\t' {
            start = Some(index);
        }
        if escape {
            buffer.push(byte);
            escape = false;
            continue;
        }
        if byte == b'\\' && quote != Some(b'\'') {
            escape = true;
            continue;
        }
        if let Some(active_quote) = quote {
            if byte == active_quote {
                quote = None;
                continue;
            }
            if active_quote == b'"' && matches!(byte, b'$' | b'`') {
                return Err("动态 Shell 展开不能静态审查".into());
            }
            buffer.push(byte);
            continue;
        }
        if byte == b'\'' || byte == b'"' {
            quote = Some(byte);
            continue;
        }
        if b";&|<>\n\r$`()".contains(&byte) {
            return Err("复合或动态 Shell 命令需要人工检查".into());
        }
        if byte == b' ' || byte == b'\t' {
            if let Some(word_start) = start.take() {
                words.push(Word {
                    text: String::from_utf8_lossy(&buffer).into_owned(),
                    start: word_start,
                    end: index,
                });
                buffer.clear();
            }
            continue;
        }
        buffer.push(byte);
    }
    if quote.is_some() || escape {
        return Err("不完整的 Shell 引号".into());
    }
    if let Some(word_start) = start {
        words.push(Word {
            text: String::from_utf8_lossy(&buffer).into_owned(),
            start: word_start,
            end: command.len(),
        });
    }
    Ok(words)
}

fn base_name(value: &str) -> String {
    Path::new(value)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(value)
        .to_owned()
}

fn is_interpreter(name: &str) -> bool {
    matches!(
        name,
        "bash" | "sh" | "zsh" | "node" | "nodejs" | "ruby" | "perl" | "php"
    ) || name
        .strip_prefix("python")
        .is_some_and(|suffix| suffix.chars().all(|ch| ch.is_ascii_digit() || ch == '.'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captures_simple_script_and_rejects_complex_shell() {
        let directory = std::env::temp_dir().join(format!("csai-script-review-{}", Uuid::new_v4()));
        fs::create_dir_all(&directory).unwrap();
        let script = directory.join("probe.py");
        fs::write(&script, "print('ok')\n").unwrap();

        let snapshot = capture("python3 probe.py --value 1", "", &directory);
        assert!(snapshot.applicable);
        assert!(snapshot.complete);
        assert_eq!(snapshot.size, 12);
        assert_eq!(snapshot.sha256.len(), 64);

        let complex = capture("python3 probe.py && echo done", "", &directory);
        assert!(complex.applicable);
        assert!(!complex.complete);
        assert!(complex.problem.contains("复合"));
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn pins_reviewed_bytes_and_rejects_changed_script() {
        let directory = std::env::temp_dir().join(format!("csai-script-pin-{}", Uuid::new_v4()));
        fs::create_dir_all(&directory).unwrap();
        let script = directory.join("probe.sh");
        fs::write(&script, "printf ok\n").unwrap();
        let snapshot = capture("sh probe.sh", "", &directory);
        assert!(snapshot.complete);
        let pinned_command = pin(&snapshot, "sh probe.sh").unwrap();
        assert!(pinned_command.contains(".csai-approved-"));
        let pinned_path = pinned_command
            .strip_prefix("sh '")
            .and_then(|value| value.strip_suffix('\''))
            .unwrap();
        assert_eq!(fs::read_to_string(pinned_path).unwrap(), "printf ok\n");

        fs::write(&script, "printf changed\n").unwrap();
        assert!(pin(&snapshot, "sh probe.sh").is_err());
        fs::remove_dir_all(directory).unwrap();
    }
}
