//! Loads the library's pictures (covers and art, `file://` paths `Image::from_uri` is
//! given) on two worker threads with the `image` crate: what egui's extras did for this,
//! without their loaders for every scheme and format. A picture larger than a card ever
//! shows is scaled down before it's uploaded.

use peerparty_core::sync::{Condvar, Mutex};
use std::collections::{HashMap, VecDeque};
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use eframe::egui;
use egui::ColorImage;
use egui::load::{ImageLoadResult, ImageLoader, ImagePoll, LoadError, SizeHint};

/// The longest side a picture is kept at (a tall cover at twice the display scale).
const MAX_SIDE: u32 = 1024;

enum Entry {
    Pending,
    Ready(Arc<ColorImage>),
    Failed(String),
}

struct CacheEntry {
    entry: Entry,
    last_used: u64,
}

#[derive(Default)]
struct Queue {
    jobs: VecDeque<(Arc<str>, egui::Context)>,
    closed: bool,
}

#[derive(Default)]
struct Shared {
    cache: Mutex<HashMap<Arc<str>, CacheEntry>>,
    queue: Mutex<Queue>,
    wake: Condvar,
    ready_bytes: AtomicUsize,
    pending_count: AtomicUsize,
    pending_jobs: AtomicUsize,
}

impl Shared {
    fn account_removed(&self, entry: &Entry) {
        match entry {
            Entry::Ready(img) => {
                self.ready_bytes
                    .fetch_sub(img.pixels.len() * 4, Ordering::Relaxed);
            }
            Entry::Pending => {
                self.pending_count.fetch_sub(1, Ordering::Relaxed);
            }
            Entry::Failed(_) => {}
        }
    }

    fn account_inserted(&self, entry: &Entry) {
        match entry {
            Entry::Ready(img) => {
                self.ready_bytes
                    .fetch_add(img.pixels.len() * 4, Ordering::Relaxed);
            }
            Entry::Pending => {
                self.pending_count.fetch_add(1, Ordering::Relaxed);
            }
            Entry::Failed(_) => {}
        }
    }
}

#[derive(Default)]
pub struct FileImages {
    shared: Arc<Shared>,
    started: std::sync::Once,
    use_seq: AtomicU64,
}

impl Drop for FileImages {
    fn drop(&mut self) {
        let mut q = self.shared.queue.lock();
        q.closed = true;
        q.jobs.clear();
        self.shared.pending_jobs.store(0, Ordering::Relaxed);
        drop(q);
        self.shared.wake.notify_all();
    }
}

/// Lets `ctx` show `file://` pictures.
pub fn install(ctx: &egui::Context) {
    ctx.add_image_loader(Arc::new(FileImages::default()));
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Decodes valid `%XX` escapes in a `file://` URI path into UTF-8.
fn percent_decode(s: &str) -> Option<String> {
    if !s.as_bytes().contains(&b'%') {
        return Some(s.to_owned());
    }
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while let Some(&byte) = b.get(i) {
        if byte == b'%'
            && let (Some(&b1), Some(&b2)) = (b.get(i + 1), b.get(i + 2))
            && let (Some(hi), Some(lo)) = (hex_digit(b1), hex_digit(b2))
        {
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(byte);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// The file a `file://` URI names (`file:///C:/...` on Windows, `file://server/share/...`
/// for UNC paths, and `file:///path/...` on POSIX).
fn path_of(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let b = rest.as_bytes();
    let decoded = if matches!(b, [b'/', _, b':', ..]) {
        percent_decode(rest.get(1..).unwrap_or(rest))?
    } else if !rest.starts_with('/') {
        format!("//{}", percent_decode(rest)?)
    } else {
        percent_decode(rest)?
    };
    Some(PathBuf::from(decoded))
}

/// The maximum cover file size read into memory.
const MAX_COVER_FILE_BYTES: u64 = 32 << 20;
/// Maximum decoded image width or height accepted before thumbnailing.
const MAX_IMAGE_DIM: u32 = 8192;
/// Maximum allocation budget handed to the `image` decoder.
const MAX_IMAGE_ALLOC_BYTES: u64 = 128 << 20;
/// Maximum queued cover decode jobs waiting for workers.
const MAX_PENDING_JOBS: usize = 256;

#[derive(Debug, thiserror::Error)]
pub(crate) enum DecodeError {
    #[error("not a file")]
    NotAFile,
    #[error("cover file too large ({0} bytes)")]
    TooLarge(u64),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Image(#[from] image::ImageError),
}

/// Decodes a regular image file at `path` with bounded file size and decoder limits,
/// scaling down so neither dimension exceeds `max_side`.
pub(crate) fn load_bounded_thumbnail(
    path: &Path,
    max_side: u32,
) -> Result<image::RgbaImage, DecodeError> {
    let file = std::fs::File::open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(DecodeError::NotAFile);
    }
    if meta.len() > MAX_COVER_FILE_BYTES {
        return Err(DecodeError::TooLarge(meta.len()));
    }
    let mut bytes = Vec::with_capacity(meta.len().min(MAX_COVER_FILE_BYTES) as usize);
    file.take(MAX_COVER_FILE_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_COVER_FILE_BYTES {
        return Err(DecodeError::TooLarge(bytes.len() as u64));
    }
    let mut reader = image::ImageReader::new(Cursor::new(&bytes)).with_guessed_format()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_DIM);
    limits.max_image_height = Some(MAX_IMAGE_DIM);
    limits.max_alloc = Some(MAX_IMAGE_ALLOC_BYTES);
    reader.limits(limits);
    let mut img = reader.decode()?;
    if max_side > 0 && img.width().max(img.height()) > max_side {
        img = img.thumbnail(max_side, max_side);
    }
    Ok(img.to_rgba8())
}

/// The picture at `uri`, decoded and no larger than `MAX_SIDE`.
fn decode(uri: &str) -> Result<ColorImage, DecodeError> {
    let path = path_of(uri).ok_or(DecodeError::NotAFile)?;
    let rgba = load_bounded_thumbnail(&path, MAX_SIDE)?;
    Ok(ColorImage::from_rgba_unmultiplied(
        [rgba.width() as usize, rgba.height() as usize],
        rgba.as_raw(),
    ))
}

impl FileImages {
    fn next_seq(&self) -> u64 {
        self.use_seq.fetch_add(1, Ordering::Relaxed) + 1
    }

    fn start(&self) {
        self.started.call_once(|| {
            let workers = std::thread::available_parallelism().map_or(2, |n| n.get().clamp(2, 4));
            for _ in 0..workers {
                let shared = self.shared.clone();
                std::thread::spawn(move || {
                    loop {
                        let (uri, ctx) = {
                            let mut q = shared.queue.lock();
                            loop {
                                if let Some(job) = q.jobs.pop_back() {
                                    shared.pending_jobs.store(q.jobs.len(), Ordering::Relaxed);
                                    break job;
                                }
                                if q.closed {
                                    return;
                                }
                                q = shared.wake.wait(q);
                            }
                        };
                        let entry = match decode(&uri) {
                            Ok(img) => Entry::Ready(Arc::new(img)),
                            Err(e) => Entry::Failed(e.to_string()),
                        };
                        let mut cache = shared.cache.lock();
                        // Forgotten while it loaded: not put back.
                        if let Some(slot) = cache.get_mut(&uri) {
                            let prev = std::mem::replace(&mut slot.entry, entry);
                            shared.account_removed(&prev);
                            shared.account_inserted(&slot.entry);
                        }
                        drop(cache);
                        ctx.request_repaint();
                    }
                });
            }
        });
    }
}

impl ImageLoader for FileImages {
    fn id(&self) -> &str {
        concat!(module_path!(), "::FileImages")
    }

    fn load(&self, ctx: &egui::Context, uri: &str, _: SizeHint) -> ImageLoadResult {
        if !uri.starts_with("file://") {
            return Err(LoadError::NotSupported);
        }
        let mut cache = self.shared.cache.lock();
        if let Some(slot) = cache.get_mut(uri) {
            return match &slot.entry {
                Entry::Ready(img) => {
                    let img = img.clone();
                    slot.last_used = self.next_seq();
                    Ok(ImagePoll::Ready { image: img })
                }
                Entry::Failed(e) => {
                    let err = e.clone();
                    slot.last_used = self.next_seq();
                    Err(LoadError::Loading(err))
                }
                Entry::Pending => Ok(ImagePoll::Pending { size: None }),
            };
        }
        // Check queue saturation before O(N) LRU eviction so a full queue never
        // evicts warm decoded covers. Lock order remains `cache` -> `queue`.
        if self.shared.pending_jobs.load(Ordering::Relaxed) >= MAX_PENDING_JOBS {
            return Ok(ImagePoll::Pending { size: None });
        }
        const MAX_CACHE_ENTRIES: usize = 256;
        if cache.len() >= MAX_CACHE_ENTRIES {
            let evict_key = cache
                .iter()
                .filter(|(_, v)| !matches!(v.entry, Entry::Pending))
                .min_by_key(|(_, v)| v.last_used)
                .map(|(k, _)| k.clone());
            if let Some(k) = evict_key {
                if let Some(removed) = cache.remove(&k) {
                    self.shared.account_removed(&removed.entry);
                }
            } else {
                return Ok(ImagePoll::Pending { size: None });
            }
        }
        let mut q = self.shared.queue.lock();
        if q.jobs.len() >= MAX_PENDING_JOBS {
            return Ok(ImagePoll::Pending { size: None });
        }
        let key: Arc<str> = Arc::from(uri);
        if let Some(prev) = cache.insert(
            Arc::clone(&key),
            CacheEntry {
                entry: Entry::Pending,
                last_used: self.next_seq(),
            },
        ) {
            self.shared.account_removed(&prev.entry);
        }
        self.shared.pending_count.fetch_add(1, Ordering::Relaxed);
        q.jobs.push_back((key, ctx.clone()));
        self.shared
            .pending_jobs
            .store(q.jobs.len(), Ordering::Relaxed);
        drop(q);
        drop(cache);
        self.start();
        self.shared.wake.notify_one();
        Ok(ImagePoll::Pending { size: None })
    }

    fn forget(&self, uri: &str) {
        if let Some(removed) = self.shared.cache.lock().remove(uri) {
            self.shared.account_removed(&removed.entry);
        }
    }

    fn forget_all(&self) {
        let mut cache = self.shared.cache.lock();
        cache.clear();
        self.shared.ready_bytes.store(0, Ordering::Relaxed);
        self.shared.pending_count.store(0, Ordering::Relaxed);
    }

    fn byte_size(&self) -> usize {
        self.shared.ready_bytes.load(Ordering::Relaxed)
    }

    fn has_pending(&self) -> bool {
        self.shared.pending_count.load(Ordering::Relaxed) > 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_uris_name_their_files() {
        #[cfg(windows)]
        assert_eq!(
            path_of("file:///C:/Games/x/cover.jpg"),
            Some(PathBuf::from("C:/Games/x/cover.jpg"))
        );
        assert_eq!(
            path_of("file:///home/kim/cover.png"),
            Some(PathBuf::from("/home/kim/cover.png"))
        );
        assert_eq!(path_of("https://example.com/a.png"), None);
    }

    #[test]
    fn file_uris_percent_decode_reserved_and_utf8() {
        assert_eq!(
            path_of("file:///home/kim/100%25%20%231%3F/cover.png"),
            Some(PathBuf::from("/home/kim/100% #1?/cover.png"))
        );
        assert_eq!(
            path_of("file:///home/kim/caf%C3%A9.png"),
            Some(PathBuf::from("/home/kim/café.png"))
        );
        assert_eq!(
            path_of("file:///home/kim/raw%ZZ%2.png"),
            Some(PathBuf::from("/home/kim/raw%ZZ%2.png"))
        );
        assert_eq!(
            path_of("file://server/share/art%231%3Fv=100%25.png"),
            Some(PathBuf::from("//server/share/art#1?v=100%.png"))
        );
        assert_eq!(path_of("file:///home/kim/bad%FF.png"), None);
    }

    /// A big picture comes back scaled to `MAX_SIDE`, its shape kept.
    #[test]
    fn large_pictures_are_scaled_down() {
        let dir = std::env::temp_dir().join(format!("peerparty-covers-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("big.png");
        image::RgbaImage::from_pixel(1200, 1800, image::Rgba([10, 20, 30, 255]))
            .save(&file)
            .unwrap();
        let uri = format!("file:///{}", file.display().to_string().replace('\\', "/"));
        let img = decode(&uri).unwrap();
        assert_eq!(img.size[1], 1024);
        assert!((682..=683).contains(&img.size[0]), "{:?}", img.size);
        assert_eq!(img.pixels[0], egui::Color32::from_rgb(10, 20, 30));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A 2400x3600 RGBA picture scales to `MAX_SIDE`, preserving aspect ratio and alpha.
    #[test]
    fn very_large_rgba_picture_preserves_aspect_and_alpha() {
        let dir = std::env::temp_dir().join(format!("pp-covers-xl-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("xl.png");
        image::RgbaImage::from_pixel(2400, 3600, image::Rgba([80, 120, 160, 128]))
            .save(&file)
            .unwrap();
        let uri = format!("file:///{}", file.display().to_string().replace('\\', "/"));
        let img = decode(&uri).unwrap();
        assert_eq!(img.size[1], MAX_SIDE as usize);
        assert!((682..=683).contains(&img.size[0]), "{:?}", img.size);
        assert!(img.pixels[0].a() > 0, "alpha should be preserved");
        assert_eq!(img.pixels[0].a(), 128);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Pictures already within `MAX_SIDE` are returned unchanged.
    #[test]
    fn small_picture_is_not_resized_and_keeps_pixels() {
        let dir = std::env::temp_dir().join(format!("pp-covers-small-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("small.png");
        let mut src = image::RgbaImage::from_pixel(400, 600, image::Rgba([12, 34, 56, 255]));
        src.put_pixel(10, 20, image::Rgba([200, 100, 50, 255]));
        src.save(&file).unwrap();
        let uri = format!("file:///{}", file.display().to_string().replace('\\', "/"));
        let img = decode(&uri).unwrap();
        assert_eq!(img.size, [400, 600]);
        assert_eq!(img.pixels[0], egui::Color32::from_rgb(12, 34, 56));
        assert_eq!(
            img.pixels[20 * 400 + 10],
            egui::Color32::from_rgb(200, 100, 50)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Corrupt and truncated image bytes fail cleanly without panicking.
    #[test]
    fn corrupt_and_truncated_bytes_return_err() {
        let dir = std::env::temp_dir().join(format!("pp-covers-bad-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let corrupt = dir.join("corrupt.png");
        std::fs::write(&corrupt, b"not a valid png file at all").unwrap();
        let uri = format!(
            "file:///{}",
            corrupt.display().to_string().replace('\\', "/")
        );
        assert!(matches!(decode(&uri), Err(DecodeError::Image(_))));

        let truncated = dir.join("truncated.png");
        std::fs::write(&truncated, b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR").unwrap();
        let uri = format!(
            "file:///{}",
            truncated.display().to_string().replace('\\', "/")
        );
        assert!(matches!(decode(&uri), Err(DecodeError::Image(_))));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dropping_loader_shuts_down_workers() {
        let loader = FileImages::default();
        loader.start();
        let shared = Arc::clone(&loader.shared);
        drop(loader);
        assert!(shared.queue.lock().closed);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while Arc::strong_count(&shared) > 1 && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(
            Arc::strong_count(&shared),
            1,
            "worker threads should exit after FileImages is dropped"
        );
    }

    #[test]
    fn atomic_counters_track_pending_ready_failed_forget_and_clear() {
        let loader = FileImages::default();
        assert_eq!(loader.byte_size(), 0);
        assert!(!loader.has_pending());

        let img = Arc::new(ColorImage::new([4, 5], vec![egui::Color32::WHITE; 20]));
        let img_bytes = img.pixels.len() * 4;
        {
            let mut cache = loader.shared.cache.lock();
            let pending = Entry::Pending;
            loader.shared.account_inserted(&pending);
            cache.insert(
                Arc::from("file:///a.png"),
                CacheEntry {
                    entry: pending,
                    last_used: 1,
                },
            );
            let pending2 = Entry::Pending;
            loader.shared.account_inserted(&pending2);
            cache.insert(
                Arc::from("file:///b.png"),
                CacheEntry {
                    entry: pending2,
                    last_used: 2,
                },
            );
        }
        assert!(loader.has_pending());
        assert_eq!(loader.byte_size(), 0);

        {
            let mut cache = loader.shared.cache.lock();
            if let Some(slot) = cache.get_mut("file:///a.png") {
                let prev = std::mem::replace(&mut slot.entry, Entry::Ready(Arc::clone(&img)));
                loader.shared.account_removed(&prev);
                loader.shared.account_inserted(&slot.entry);
            }
            if let Some(slot) = cache.get_mut("file:///b.png") {
                let prev = std::mem::replace(&mut slot.entry, Entry::Failed("boom".to_string()));
                loader.shared.account_removed(&prev);
                loader.shared.account_inserted(&slot.entry);
            }
        }
        assert!(!loader.has_pending());
        assert_eq!(loader.byte_size(), img_bytes);

        loader.forget("file:///a.png");
        assert_eq!(loader.byte_size(), 0);
        assert!(!loader.has_pending());

        {
            let mut cache = loader.shared.cache.lock();
            let ready = Entry::Ready(img);
            loader.shared.account_inserted(&ready);
            cache.insert(
                Arc::from("file:///c.png"),
                CacheEntry {
                    entry: ready,
                    last_used: 3,
                },
            );
        }
        assert_eq!(loader.byte_size(), img_bytes);
        loader.forget_all();
        assert_eq!(loader.byte_size(), 0);
        assert!(!loader.has_pending());
    }

    #[test]
    fn full_queue_skips_eviction_and_preserves_warm_covers() {
        let loader = FileImages::default();
        let img = Arc::new(ColorImage::new([2, 2], vec![egui::Color32::BLACK; 4]));
        let img_bytes = img.pixels.len() * 4;
        {
            let mut cache = loader.shared.cache.lock();
            for i in 0..256 {
                let entry = Entry::Ready(Arc::clone(&img));
                loader.shared.account_inserted(&entry);
                cache.insert(
                    Arc::from(format!("file:///warm-{i}.png")),
                    CacheEntry {
                        entry,
                        last_used: i as u64 + 1,
                    },
                );
            }
        }
        loader
            .shared
            .pending_jobs
            .store(MAX_PENDING_JOBS, Ordering::Relaxed);
        let ctx = egui::Context::default();
        let res = loader.load(&ctx, "file:///new-cover.png", SizeHint::default());
        assert!(matches!(res, Ok(ImagePoll::Pending { size: None })));
        assert_eq!(loader.shared.cache.lock().len(), 256);
        assert!(
            loader
                .shared
                .cache
                .lock()
                .contains_key("file:///warm-0.png")
        );
        assert_eq!(loader.byte_size(), img_bytes * 256);
        assert!(!loader.has_pending());
    }
}
