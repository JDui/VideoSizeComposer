use super::*;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::atomic::AtomicUsize;

const CACHE_ITEMS: usize = 512;
const MAX_THUMBNAIL_BYTES: usize = 128 * 1024;
const MAX_CACHE_RECORD_BYTES: u64 = 160 * 1024;

// Only immutable source information enters the cache. Every import gets a
// fresh queue identity and the preset selected for that import.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
struct FileStamp {
    bytes: u64,
    modified: SystemTime,
}

fn file_stamp(path: &Path) -> Option<FileStamp> {
    // INSV metadata describes both lenses, and a second lens may appear later.
    if is_insv(path) {
        return None;
    }
    let metadata = path.metadata().ok()?;
    Some(FileStamp {
        bytes: metadata.len(),
        modified: metadata.modified().ok()?,
    })
}

#[derive(Default)]
struct ProbeCache {
    entries: HashMap<PathBuf, (FileStamp, QueueItem)>,
    order: VecDeque<PathBuf>,
}

impl ProbeCache {
    fn insert(&mut self, path: &Path, stamp: FileStamp, item: &QueueItem) {
        if !self.entries.contains_key(path) {
            if self.order.len() >= CACHE_ITEMS {
                if let Some(oldest) = self.order.pop_front() {
                    self.entries.remove(&oldest);
                }
            }
            self.order.push_back(path.to_owned());
        }
        self.entries.insert(path.to_owned(), (stamp, item.clone()));
    }
}

fn cache() -> &'static Mutex<ProbeCache> {
    static CACHE: OnceLock<Mutex<ProbeCache>> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

#[derive(Serialize, Deserialize)]
struct DiskEntry {
    revision: u64,
    stamp: FileStamp,
    item: QueueItem,
    thumbnail: String,
}

struct DiskCache {
    directory: PathBuf,
    revision: u64,
    writes: AtomicUsize,
}

impl DiskCache {
    fn open() -> Option<Self> {
        let directory = dirs::cache_dir()?.join("VideoSizeComposer").join("media");
        fs::create_dir_all(&directory).ok()?;
        let mut revision = DefaultHasher::new();
        // Bump this when the probe interpretation or wire format changes.
        "media-probe-v2".hash(&mut revision);
        for name in ["ffprobe", "ffmpeg"] {
            let mut tool = PathBuf::from(resolve_tool(name));
            if !tool.is_absolute() {
                let executable = if cfg!(windows) {
                    format!("{name}.exe")
                } else {
                    name.to_string()
                };
                tool = std::env::split_paths(&std::env::var_os("PATH")?)
                    .map(|dir| dir.join(&executable))
                    .find(|path| path.is_file())?;
            }
            tool.hash(&mut revision);
            file_stamp(&tool)?.hash(&mut revision);
        }
        let store = Self {
            directory,
            revision: revision.finish(),
            writes: AtomicUsize::new(0),
        };
        store.prune();
        Some(store)
    }

    fn entry_path(&self, source: &Path) -> PathBuf {
        let mut key = DefaultHasher::new();
        source.hash(&mut key);
        self.directory.join(format!("{:016x}.json", key.finish()))
    }

    fn read(&self, source: &Path, stamp: FileStamp) -> Option<QueueItem> {
        let path = self.entry_path(source);
        let mut file = fs::File::open(path).ok()?;
        let bytes = file.metadata().ok()?.len();
        if bytes > MAX_CACHE_RECORD_BYTES {
            return None;
        }
        let mut data = Vec::with_capacity(bytes as usize);
        file.read_to_end(&mut data).ok()?;
        let mut entry: DiskEntry = serde_json::from_slice(&data).ok()?;
        if entry.revision != self.revision
            || entry.stamp != stamp
            || Path::new(&entry.item.source) != source
        {
            return None;
        }
        entry.item.thumbnail = entry.thumbnail;
        Some(entry.item)
    }

    fn write(&self, source: &Path, stamp: FileStamp, mut item: QueueItem) -> io::Result<()> {
        let thumbnail = std::mem::take(&mut item.thumbnail);
        let entry = DiskEntry {
            revision: self.revision,
            stamp,
            item,
            thumbnail,
        };
        write_json_atomic(&self.entry_path(source), &entry)?;
        if self.writes.fetch_add(1, Ordering::Relaxed) % 32 == 31 {
            self.prune();
        }
        Ok(())
    }

    fn prune(&self) {
        let Ok(files) = fs::read_dir(&self.directory) else {
            return;
        };
        let mut entries: Vec<_> = files
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name();
                let stem = name.to_str()?.strip_suffix(".json")?;
                if stem.len() != 16 || !stem.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                    return None;
                }
                Some((entry.metadata().ok()?.modified().ok()?, entry.path()))
            })
            .collect();
        if entries.len() > CACHE_ITEMS {
            entries.sort_unstable();
            for (_, path) in entries.drain(..entries.len() - CACHE_ITEMS) {
                let _ = fs::remove_file(path);
            }
        }
    }
}

fn disk_cache() -> Option<&'static DiskCache> {
    static STORE: OnceLock<Option<DiskCache>> = OnceLock::new();
    STORE.get_or_init(DiskCache::open).as_ref()
}

fn cached_item(path: &Path, stamp: FileStamp, preset_id: &str) -> Option<QueueItem> {
    let in_memory = cache()
        .lock()
        .ok()?
        .entries
        .get(path)
        .filter(|(stored, _)| *stored == stamp)
        .map(|(_, item)| item.clone());
    let mut item = in_memory.or_else(|| {
        let item = disk_cache()?.read(path, stamp)?;
        cache().lock().ok()?.insert(path, stamp, &item);
        Some(item)
    })?;
    item.id = Uuid::new_v4().to_string();
    item.preset_id = preset_id.to_owned();
    Some(item)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ImportPlan {
    paths: Vec<String>,
    cached: Vec<QueueItem>,
}

#[tauri::command]
pub(super) async fn prepare_media_import(
    paths: Vec<String>,
    preset_id: String,
    existing: Vec<String>,
) -> Result<ImportPlan, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let paths = collect_media_files(paths);
        if paths.is_empty() {
            return Err("没有找到支持的媒体文件（视频或音频）".into());
        }
        let path_key = |source: &str| {
            if cfg!(windows) {
                source.to_lowercase()
            } else {
                source.to_owned()
            }
        };
        let mut known: HashSet<_> = existing.iter().map(|source| path_key(source)).collect();
        let mut plan = ImportPlan {
            paths: Vec::new(),
            cached: Vec::new(),
        };
        for path in paths {
            let source = path.to_string_lossy().into_owned();
            if !known.insert(path_key(&source)) {
                continue;
            }
            if let Some(item) =
                file_stamp(&path).and_then(|stamp| cached_item(&path, stamp, &preset_id))
            {
                plan.cached.push(item);
            }
            plan.paths.push(source);
        }
        Ok(plan)
    })
    .await
    .map_err(|error| format!("扫描媒体失败：{error}"))?
}

#[tauri::command]
pub(super) async fn probe_media_file(
    source: String,
    preset_id: String,
) -> Result<QueueItem, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let path = Path::new(&source);
        let stamp = file_stamp(path);
        let item = probe_video_metadata(path, &preset_id)?;
        if let Some(stamp) = stamp.filter(|stamp| Some(*stamp) == file_stamp(path)) {
            if let Ok(mut cache) = cache().lock() {
                cache.insert(path, stamp, &item);
            }
            if let Some(store) = disk_cache() {
                let _ = store.write(path, stamp, item.clone());
            }
        }
        Ok(item)
    })
    .await
    .map_err(|error| format!("媒体探测任务异常：{error}"))?
}

#[tauri::command]
pub(super) async fn load_media_thumbnail(source: String, duration: f64) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let path = Path::new(&source);
        let stamp = file_stamp(path);
        let thumbnail = generate_thumbnail(path, duration);
        if !thumbnail.is_empty() && thumbnail.len() <= MAX_THUMBNAIL_BYTES {
            if let Some(stamp) = stamp.filter(|stamp| Some(*stamp) == file_stamp(path)) {
                let updated = cache().lock().ok().and_then(|mut cache| {
                    let (stored, item) = cache.entries.get_mut(path)?;
                    if *stored == stamp {
                        item.thumbnail.clone_from(&thumbnail);
                        Some(item.clone())
                    } else {
                        None
                    }
                });
                if let (Some(item), Some(store)) = (updated, disk_cache()) {
                    let _ = store.write(path, stamp, item);
                }
            }
        }
        thumbnail
    })
    .await
    .map_err(|error| format!("缩略图生成失败：{error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disk_entry_preserves_thumbnail_and_rejects_changed_source_or_tools() {
        let directory = std::env::temp_dir().join(format!("vsc-cache-{}", Uuid::new_v4()));
        let mut store = DiskCache {
            directory: directory.clone(),
            revision: 1,
            writes: AtomicUsize::new(0),
        };
        let source = directory.join("测试 clip.mp4");
        let stamp = FileStamp {
            bytes: 1000,
            modified: SystemTime::now(),
        };
        let item = QueueItem {
            source: source.to_string_lossy().into_owned(),
            width: 1920,
            thumbnail: "data:image/jpeg;base64,AAAA".into(),
            ..QueueItem::default()
        };
        store.write(&source, stamp, item).unwrap();
        let restored = store.read(&source, stamp).unwrap();
        assert_eq!(restored.width, 1920);
        assert_eq!(restored.thumbnail, "data:image/jpeg;base64,AAAA");
        let changed = FileStamp {
            modified: stamp.modified + Duration::from_secs(1),
            ..stamp
        };
        assert!(store.read(&source, changed).is_none());
        store.revision = 2;
        assert!(store.read(&source, stamp).is_none());
        fs::remove_dir_all(directory).unwrap();
    }
}
