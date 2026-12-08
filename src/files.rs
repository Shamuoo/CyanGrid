use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;
use tokio::fs;
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

#[derive(Debug, Clone, Serialize)]
pub struct FileEntry {
    pub name: String,
    pub rel_path: String,
    pub is_dir: bool,
    pub size_bytes: u64,
    pub modified_secs: u64,
    pub mime: String,
}

#[derive(Debug, Serialize)]
pub struct ListResponse {
    pub root: String,
    pub path: String,
    pub parent: Option<String>,
    pub in_recycle_bin: bool,
    pub entries: Vec<FileEntry>,
}

#[derive(Debug, Deserialize)]
pub struct MkdirRequest {
    pub path: String,
    pub name: String,
}

#[derive(Debug, Deserialize)]
pub struct RenameRequest {
    pub path: String,
    pub new_name: String,
}

#[derive(Debug, Deserialize)]
pub struct DeleteRequest {
    pub path: String,
    #[serde(default)]
    pub permanent: bool,
}

/// Prefer the unified cross-node cluster mount; fall back to local pool.
pub fn cluster_root() -> PathBuf {
    let cluster = PathBuf::from("/mnt/cyangrid/cluster");
    if cluster.is_dir() {
        return cluster;
    }
    let pool = PathBuf::from("/mnt/cyangrid/pool");
    if pool.is_dir() {
        return pool;
    }
    cluster
}

pub fn split_path_query(raw: &str) -> (&str, HashMap<String, String>) {
    let mut map = HashMap::new();
    let Some((path, qs)) = raw.split_once('?') else {
        return (raw, map);
    };
    for pair in qs.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        map.insert(url_decode(k), url_decode(v));
    }
    (path, map)
}

pub fn url_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hex = &input[i + 1..i + 3];
                if let Ok(val) = u8::from_str_radix(hex, 16) {
                    out.push(val);
                    i += 3;
                } else {
                    out.push(b'%');
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Sanitize a single filename or folder name (no slashes or traversal).
fn validate_single_name(name: &str) -> Result<String, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        return Err("Invalid file or folder name.".to_string());
    }
    if trimmed.contains('/') || trimmed.contains('\\') || trimmed.contains('\0') {
        return Err("Name cannot contain path separators.".to_string());
    }
    Ok(trimmed.to_string())
}

/// Resolve a relative path strictly inside `root`, blocking `..` and symlink escapes.
pub fn safe_resolve(root: &Path, rel: &str) -> Result<(PathBuf, String), String> {
    if rel.contains('\0') {
        return Err("Invalid path.".to_string());
    }
    let mut clean_parts: Vec<String> = Vec::new();
    for comp in Path::new(rel.trim_start_matches('/')).components() {
        match comp {
            Component::Normal(os) => clean_parts.push(os.to_string_lossy().into_owned()),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err("Path traversal is not allowed.".to_string());
            }
        }
    }

    let mut full = root.to_path_buf();
    for part in &clean_parts {
        full.push(part);
    }

    if let (Ok(canon_root), Ok(canon_target)) = (root.canonicalize(), full.canonicalize()) {
        if !canon_target.starts_with(&canon_root) {
            return Err("Symlink escapes cluster root.".to_string());
        }
    }

    Ok((full, clean_parts.join("/")))
}

pub fn guess_mime(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "mkv" => "video/x-matroska",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "flac" => "audio/flac",
        "ogg" => "audio/ogg",
        "pdf" => "application/pdf",
        "txt" | "log" | "md" | "rs" | "sh" | "toml" | "yml" | "yaml" | "conf" | "ini" => {
            "text/plain; charset=utf-8"
        }
        "json" => "application/json; charset=utf-8",
        "html" | "htm" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" => "application/javascript; charset=utf-8",
        "zip" => "application/zip",
        "gz" | "tgz" => "application/gzip",
        _ => "application/octet-stream",
    }
}

pub fn list_directory(rel_path: &str, show_hidden: bool) -> Result<ListResponse, String> {
    let root = cluster_root();
    if !root.exists() {
        return Err(format!("Cluster storage root {} is not mounted.", root.display()));
    }
    let (target, clean_rel) = safe_resolve(&root, rel_path)?;
    if !target.is_dir() {
        return Err(format!("Not a directory: /{clean_rel}"));
    }

    let mut entries = Vec::new();
    let rd = std::fs::read_dir(&target).map_err(|e| format!("Failed to read directory: {e}"))?;
    for item in rd.flatten() {
        let name = item.file_name().to_string_lossy().into_owned();
        if !show_hidden && name.starts_with('.') && name != ".RecycleBin" {
            continue;
        }
        let meta = match item.metadata() {
            Ok(m) => m,
            Err(_) => continue,
        };
        let is_dir = meta.is_dir();
        let size_bytes = if is_dir { 0 } else { meta.len() };
        let modified_secs = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let child_rel = if clean_rel.is_empty() {
            name.clone()
        } else {
            format!("{clean_rel}/{name}")
        };
        let mime = if is_dir {
            "inode/directory".to_string()
        } else {
            guess_mime(&item.path()).to_string()
        };
        entries.push(FileEntry {
            name,
            rel_path: child_rel,
            is_dir,
            size_bytes,
            modified_secs,
            mime,
        });
    }

    // Folders first, then alphabetical (case-insensitive)
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });

    let parent = if clean_rel.is_empty() {
        None
    } else {
        match clean_rel.rsplit_once('/') {
            Some((p, _)) => Some(p.to_string()),
            None => Some(String::new()),
        }
    };

    let in_recycle_bin =
        clean_rel == ".RecycleBin" || clean_rel.starts_with(".RecycleBin/");

    Ok(ListResponse {
        root: root.display().to_string(),
        path: clean_rel,
        parent,
        in_recycle_bin,
        entries,
    })
}

pub fn create_folder(req: &MkdirRequest) -> Result<String, String> {
    let root = cluster_root();
    let folder = validate_single_name(&req.name)?;
    let (parent_dir, clean_parent) = safe_resolve(&root, &req.path)?;
    if !parent_dir.is_dir() {
        return Err("Parent folder does not exist.".to_string());
    }
    let dest = parent_dir.join(&folder);
    std::fs::create_dir(&dest).map_err(|e| format!("Failed to create folder: {e}"))?;
    let rel = if clean_parent.is_empty() {
        folder
    } else {
        format!("{clean_parent}/{folder}")
    };
    Ok(format!("Created folder /{rel}"))
}

pub fn rename_entry(req: &RenameRequest) -> Result<String, String> {
    let root = cluster_root();
    let new_name = validate_single_name(&req.new_name)?;
    let (src, clean_rel) = safe_resolve(&root, &req.path)?;
    if clean_rel.is_empty() || clean_rel == ".RecycleBin" {
        return Err("Cannot rename root or .RecycleBin.".to_string());
    }
    if !src.exists() {
        return Err("Source path does not exist.".to_string());
    }
    let parent = src.parent().ok_or("Invalid source parent.")?;
    let dst = parent.join(&new_name);
    if dst.exists() {
        return Err(format!("'{new_name}' already exists."));
    }
    std::fs::rename(&src, &dst).map_err(|e| format!("Rename failed: {e}"))?;
    Ok(format!("Renamed /{clean_rel} -> {new_name}"))
}

/// Moves files to `<root>/.RecycleBin/web/` by default, or deletes permanently if requested.
pub fn delete_entry(req: &DeleteRequest) -> Result<String, String> {
    let root = cluster_root();
    let (target, clean_rel) = safe_resolve(&root, &req.path)?;
    if clean_rel.is_empty() || clean_rel == ".RecycleBin" {
        return Err("Cannot delete root or .RecycleBin itself.".to_string());
    }
    if !target.exists() {
        return Err("Path does not exist.".to_string());
    }

    let already_in_bin = clean_rel.starts_with(".RecycleBin/");
    if req.permanent || already_in_bin {
        if target.is_dir() {
            std::fs::remove_dir_all(&target).map_err(|e| format!("Delete failed: {e}"))?;
        } else {
            std::fs::remove_file(&target).map_err(|e| format!("Delete failed: {e}"))?;
        }
        return Ok(format!("Permanently deleted /{clean_rel}"));
    }

    let bin_dir = root.join(".RecycleBin").join("web");
    std::fs::create_dir_all(&bin_dir).map_err(|e| format!("Failed to prepare .RecycleBin: {e}"))?;
    let fname = target
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "item".to_string());
    let ts = std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let dest = bin_dir.join(format!("{ts}_{fname}"));

    if let Err(rename_err) = std::fs::rename(&target, &dest) {
        if target.is_file() {
            std::fs::copy(&target, &dest)
                .map_err(|e| format!("Move to .RecycleBin failed ({rename_err} / {e})"))?;
            let _ = std::fs::remove_file(&target);
        } else {
            return Err(format!("Move to .RecycleBin failed: {rename_err}"));
        }
    }
    Ok(format!("Moved /{clean_rel} to .RecycleBin"))
}

/// Stream a file directly to the TCP socket (safe for multi-GB files on low-RAM nodes).
pub async fn stream_download(
    socket: &mut TcpStream,
    query: &HashMap<String, String>,
) {
    let rel = query.get("path").map(String::as_str).unwrap_or("");
    let inline = query.get("inline").map(String::as_str) == Some("1");
    let root = cluster_root();

    let (target, _) = match safe_resolve(&root, rel) {
        Ok(r) => r,
        Err(e) => {
            let _ = write_plain(socket, "400 Bad Request", &e).await;
            return;
        }
    };

    let mut file = match fs::File::open(&target).await {
        Ok(f) => f,
        Err(e) => {
            let _ = write_plain(socket, "404 Not Found", &format!("Cannot open file: {e}")).await;
            return;
        }
    };

    let meta = match file.metadata().await {
        Ok(m) if m.is_file() => m,
        _ => {
            let _ = write_plain(socket, "400 Bad Request", "Target is not a regular file.").await;
            return;
        }
    };

    let fname = target
        .file_name()
        .map(|s| s.to_string_lossy().replace('"', "_"))
        .unwrap_or_else(|| "download".to_string());
    let mime = guess_mime(&target);
    let disp = if inline { "inline" } else { "attachment" };

    let header = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nContent-Disposition: {disp}; filename=\"{fname}\"\r\nConnection: close\r\n\r\n",
        meta.len()
    );
    if socket.write_all(header.as_bytes()).await.is_err() {
        return;
    }
    let _ = tokio::io::copy(&mut file, socket).await;
    let _ = socket.flush().await;
}

/// Stream raw binary upload directly from BufReader to disk (uses ~64 KB RAM regardless of file size).
pub async fn stream_upload(
    reader: BufReader<&mut TcpStream>,
    query: &HashMap<String, String>,
    content_len: u64,
) -> Result<String, String> {
    let dir_rel = query.get("path").map(String::as_str).unwrap_or("");
    let raw_name = query
        .get("name")
        .ok_or_else(|| "Missing ?name= filename parameter.".to_string())?;
    let clean_name = validate_single_name(raw_name)?;

    let root = cluster_root();
    let (target_dir, clean_dir) = safe_resolve(&root, dir_rel)?;
    if !target_dir.is_dir() {
        return Err("Target upload directory does not exist.".to_string());
    }

    let dest_path = target_dir.join(&clean_name);
    let mut out_file = fs::File::create(&dest_path)
        .await
        .map_err(|e| format!("Failed to create destination file: {e}"))?;

    let mut limited = reader.take(content_len);
    let written = tokio::io::copy(&mut limited, &mut out_file)
        .await
        .map_err(|e| format!("Upload stream error: {e}"))?;
    let _ = out_file.flush().await;

    let display_path = if clean_dir.is_empty() {
        clean_name
    } else {
        format!("{clean_dir}/{clean_name}")
    };
    Ok(format!("Uploaded /{display_path} ({written} bytes)"))
}

async fn write_plain(socket: &mut TcpStream, status: &str, body: &str) -> std::io::Result<()> {
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    socket.write_all(resp.as_bytes()).await?;
    socket.flush().await
}
