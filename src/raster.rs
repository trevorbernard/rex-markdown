use std::collections::HashMap;
use std::io::{Read, Write};
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::net::UnixStream;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use image::RgbaImage;
use image::imageops::{FilterType, resize};

use crate::watch::Stamp;

const WORKERS: usize = 4;
const WIDTHS_KEPT: usize = 2;

pub enum Shown {
    Picture {
        img: Arc<RgbaImage>,
        stamp: Stamp,
        draft: bool,
    },
    Blank {
        w: u32,
        h: u32,
    },
}

struct Loaded {
    full: Arc<RgbaImage>,
    stamp: Stamp,
    fitted: Vec<Arc<RgbaImage>>,
}

impl Loaded {
    fn at(&self, max_w: f32) -> Option<Arc<RgbaImage>> {
        let (w, _) = fit(self.full.dimensions(), max_w);
        std::iter::once(&self.full)
            .chain(&self.fitted)
            .find(|img| img.width() == w)
            .cloned()
    }

    fn stretched(&self, max_w: f32) -> Arc<RgbaImage> {
        let (w, h) = fit(self.full.dimensions(), max_w);
        let from = self.fitted.last().unwrap_or(&self.full);
        Arc::new(nearest(from, (w, h)))
    }

    fn shown(&self, max_w: f32) -> Shown {
        let ready = self.at(max_w);
        Shown::Picture {
            draft: ready.is_none(),
            img: ready.unwrap_or_else(|| self.stretched(max_w)),
            stamp: self.stamp,
        }
    }

    fn keep(&mut self, fitted: Option<Arc<RgbaImage>>) {
        self.fitted.extend(fitted);
        let extra = self.fitted.len().saturating_sub(WIDTHS_KEPT);
        self.fitted.drain(..extra);
    }
}

#[derive(Default)]
enum State {
    #[default]
    Missing,
    Broken {
        stamp: Stamp,
    },
    Waiting {
        stamp: Stamp,
        size: (u32, u32),
    },
    Ready(Loaded),
    Stale {
        stamp: Stamp,
        old: Loaded,
    },
    Kept {
        broken: Stamp,
        old: Loaded,
    },
}

impl State {
    fn stamp(&self) -> Option<Stamp> {
        match self {
            State::Missing => None,
            State::Broken { stamp } | State::Waiting { stamp, .. } | State::Stale { stamp, .. } => {
                Some(*stamp)
            }
            State::Ready(loaded) => Some(loaded.stamp),
            State::Kept { broken, .. } => Some(*broken),
        }
    }

    fn loaded(&mut self) -> Option<&mut Loaded> {
        match self {
            State::Ready(loaded)
            | State::Stale { old: loaded, .. }
            | State::Kept { old: loaded, .. } => Some(loaded),
            State::Missing | State::Broken { .. } | State::Waiting { .. } => None,
        }
    }

    fn seen(self, now: Option<Stamp>, path: &Path) -> Self {
        let Some(stamp) = now else {
            return State::Missing;
        };
        match self {
            State::Ready(old) | State::Stale { old, .. } | State::Kept { old, .. } => {
                if old.stamp == stamp {
                    State::Ready(old)
                } else {
                    State::Stale { stamp, old }
                }
            }
            State::Missing | State::Broken { .. } | State::Waiting { .. } => {
                match image::image_dimensions(path) {
                    Ok(size) => State::Waiting { stamp, size },
                    Err(_) => State::Broken { stamp },
                }
            }
        }
    }

    fn failed(self) -> Self {
        match self {
            State::Waiting { stamp, .. } => State::Broken { stamp },
            State::Stale { stamp, old } => State::Kept { broken: stamp, old },
            state => state,
        }
    }
}

#[derive(Default)]
struct Raster {
    state: State,
    busy: bool,
    used: bool,
}

struct Job {
    path: PathBuf,
    stamp: Stamp,
    full: Option<Arc<RgbaImage>>,
    max_w: f32,
}

struct Done {
    path: PathBuf,
    stamp: Stamp,
    picture: Option<Picture>,
}

struct Picture {
    full: Arc<RgbaImage>,
    fitted: Option<Arc<RgbaImage>>,
}

impl Job {
    fn picture(&self) -> Option<Picture> {
        let full = match &self.full {
            Some(full) => full.clone(),
            None => Arc::new(image::open(&self.path).ok()?.into_rgba8()),
        };
        let size = fit(full.dimensions(), self.max_w);
        let fitted = (size != full.dimensions()).then(|| scaled_or_stretched(&full, size, scaled));
        Some(Picture { full, fitted })
    }

    fn run(self) -> Done {
        let picture = catch_unwind(AssertUnwindSafe(|| self.picture()));
        Done {
            path: self.path,
            stamp: self.stamp,
            picture: picture.ok().flatten(),
        }
    }
}

struct Pool {
    jobs: Sender<Job>,
    done: Receiver<Done>,
    wake: Option<UnixStream>,
}

impl Pool {
    fn new() -> Self {
        let (jobs, queue) = channel::<Job>();
        let (finished, done) = channel();
        let (wake, waker) = UnixStream::pair().ok().unzip();
        for end in [&wake, &waker].into_iter().flatten() {
            let _ = end.set_nonblocking(true);
        }
        let queue = Arc::new(Mutex::new(queue));
        let waker = Arc::new(waker);
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
        for _ in 0..cores.min(WORKERS) {
            let (queue, finished, waker) = (queue.clone(), finished.clone(), waker.clone());
            std::thread::spawn(move || {
                loop {
                    let job = queue.lock().unwrap_or_else(PoisonError::into_inner).recv();
                    let Ok(job) = job else {
                        return;
                    };
                    if finished.send(job.run()).is_err() {
                        return;
                    }
                    if let Some(mut waker) = waker.as_ref().as_ref() {
                        let _ = waker.write(&[1]);
                    }
                }
            });
        }
        Pool { jobs, done, wake }
    }
}

#[derive(Default)]
pub struct Rasters {
    images: HashMap<PathBuf, Raster>,
    pool: Option<Pool>,
    running: usize,
    new_blank: bool,
}

impl Rasters {
    pub fn fit(&mut self, path: &Path, max_w: f32) -> Option<Shown> {
        let image = self.images.entry(path.to_path_buf()).or_default();
        image.used = true;
        let now = Stamp::of(path);
        if now != image.state.stamp() {
            image.state = std::mem::take(&mut image.state).seen(now, path);
        }
        let (shown, work) = match &image.state {
            State::Missing | State::Broken { .. } => return None,
            State::Waiting { stamp, size } => {
                let (w, h) = fit(*size, max_w);
                self.new_blank |= !image.busy;
                (Shown::Blank { w, h }, Some((*stamp, None)))
            }
            State::Stale { stamp, old } => (old.shown(max_w), Some((*stamp, None))),
            State::Ready(loaded) | State::Kept { old: loaded, .. } => {
                let shown = loaded.shown(max_w);
                let rescale = matches!(shown, Shown::Picture { draft: true, .. })
                    .then(|| (loaded.stamp, Some(loaded.full.clone())));
                (shown, rescale)
            }
        };
        if let Some((stamp, full)) = work
            && !image.busy
        {
            let job = Job {
                path: path.to_path_buf(),
                stamp,
                full,
                max_w,
            };
            let pool = self.pool.get_or_insert_with(Pool::new);
            image.busy = pool.jobs.send(job).is_ok();
            self.running += usize::from(image.busy);
        }
        Some(shown)
    }

    pub fn forget_use(&mut self) {
        self.images
            .values_mut()
            .for_each(|image| image.used = false);
    }

    pub fn stale(&self) -> bool {
        (self.images.iter())
            .any(|(path, image)| image.used && Stamp::of(path) != image.state.stamp())
    }

    pub fn fd(&self) -> Option<BorrowedFd<'_>> {
        Some(self.pool.as_ref()?.wake.as_ref()?.as_fd())
    }

    fn apply(&mut self, done: Done) -> bool {
        self.running -= 1;
        let Some(image) = self.images.get_mut(&done.path) else {
            return false;
        };
        image.busy = false;
        let current = image.state.stamp() == Some(done.stamp);
        match (done.picture, image.state.loaded()) {
            (Some(new), Some(loaded)) if loaded.stamp == done.stamp => loaded.keep(new.fitted),
            (Some(new), _) if current => {
                image.state = State::Ready(Loaded {
                    full: new.full,
                    stamp: done.stamp,
                    fitted: new.fitted.into_iter().collect(),
                });
            }
            (None, _) if current => image.state = std::mem::take(&mut image.state).failed(),
            _ => {}
        }
        image.used
    }

    pub fn receive(&mut self) -> bool {
        let Some(pool) = &self.pool else {
            return false;
        };
        if let Some(mut wake) = pool.wake.as_ref() {
            while matches!(wake.read(&mut [0; 64]), Ok(n) if n > 0) {}
        }
        let done: Vec<Done> = pool.done.try_iter().collect();
        let mut any = false;
        for done in done {
            any |= self.apply(done);
        }
        any
    }

    pub fn wait_for_new(&mut self, limit: Duration) -> bool {
        if !std::mem::take(&mut self.new_blank) {
            return false;
        }
        let deadline = Instant::now() + limit;
        let mut any = false;
        while self.running > 0
            && let Some(pool) = &self.pool
            && let Ok(done) =
                (pool.done).recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            any |= self.apply(done);
        }
        any
    }

    pub fn finish(&mut self) -> bool {
        let mut any = false;
        while self.running > 0
            && let Some(pool) = &self.pool
            && let Ok(done) = pool.done.recv()
        {
            any |= self.apply(done);
        }
        any
    }
}

fn fit((w, h): (u32, u32), max_w: f32) -> (u32, u32) {
    if w as f32 <= max_w {
        return (w, h);
    }
    let to = (max_w as u32).max(1);
    let h = (h as f32 * to as f32 / w as f32).round().max(1.0) as u32;
    (to, h)
}

fn nearest(img: &RgbaImage, (w, h): (u32, u32)) -> RgbaImage {
    let (from_w, from_h) = img.dimensions();
    let source = |i: u32, from: u32, to: u32| (i as u64 * from as u64 / to as u64) as usize;
    let columns: Vec<usize> = (0..w).map(|x| source(x, from_w, w) * 4).collect();
    let stride = from_w as usize * 4;
    let mut out = RgbaImage::new(w, h);
    for (y, row) in (0..h).zip(out.chunks_exact_mut(w as usize * 4)) {
        let from = &img.as_raw()[source(y, from_h, h) * stride..][..stride];
        for (px, x) in row.chunks_exact_mut(4).zip(&columns) {
            px.copy_from_slice(&from[*x..x + 4]);
        }
    }
    out
}

fn scaled(img: &RgbaImage, (w, h): (u32, u32)) -> Arc<RgbaImage> {
    Arc::new(resize(img, w, h, FilterType::Triangle))
}

fn scaled_or_stretched(
    img: &RgbaImage,
    size: (u32, u32),
    scale: impl Fn(&RgbaImage, (u32, u32)) -> Arc<RgbaImage>,
) -> Arc<RgbaImage> {
    catch_unwind(AssertUnwindSafe(|| scale(img, size)))
        .unwrap_or_else(|_| Arc::new(nearest(img, size)))
}

pub fn downscale(img: &RgbaImage, max_w: f32) -> Arc<RgbaImage> {
    scaled(img, fit(img.dimensions(), max_w))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn describe(rasters: &Rasters, path: &Path) -> &'static str {
        match rasters.images[path].state {
            State::Missing => "missing",
            State::Broken { .. } => "broken",
            State::Waiting { .. } => "waiting",
            State::Ready(_) => "ready",
            State::Stale { .. } => "stale",
            State::Kept { .. } => "kept",
        }
    }

    #[test]
    fn a_picture_follows_its_file_through_every_state() {
        let dir = std::env::temp_dir().join(format!("rex-markdown-raster-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.png");
        let save = |w: u32| RgbaImage::new(w, 20).save(&path).unwrap();
        let mut rasters = Rasters::default();
        let mut look = |max_w: f32| {
            let width = match rasters.fit(&path, max_w) {
                Some(Shown::Picture { img, draft, .. }) => Some((img.width(), draft)),
                Some(Shown::Blank { w, .. }) => Some((w, true)),
                None => None,
            };
            let before = describe(&rasters, &path);
            rasters.finish();
            (width, before, describe(&rasters, &path))
        };

        assert_eq!(look(100.0), (None, "missing", "missing"));
        std::fs::write(&path, "not a picture").unwrap();
        assert_eq!(look(100.0), (None, "broken", "broken"));
        save(40);
        assert_eq!(look(100.0), (Some((40, true)), "waiting", "ready"));
        assert_eq!(look(30.0), (Some((30, true)), "ready", "ready"));
        assert_eq!(look(30.0), (Some((30, false)), "ready", "ready"));
        std::fs::write(&path, "no longer a picture").unwrap();
        assert_eq!(look(30.0), (Some((30, false)), "stale", "kept"));
        assert_eq!(look(20.0), (Some((20, true)), "kept", "kept"));
        assert_eq!(look(20.0), (Some((20, false)), "kept", "kept"));
        save(50);
        assert_eq!(look(100.0), (Some((40, false)), "stale", "ready"));
        assert_eq!(look(100.0), (Some((50, false)), "ready", "ready"));
        std::fs::remove_file(&path).unwrap();
        assert_eq!(look(100.0), (None, "missing", "missing"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_picture_that_cannot_be_scaled_settles_for_a_stretched_one() {
        let dir = std::env::temp_dir().join(format!("rex-markdown-scale-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.png");
        let full = Arc::new(RgbaImage::new(40, 20));
        full.save(&path).unwrap();
        let mut loaded = Loaded {
            full: full.clone(),
            stamp: Stamp::of(&path).unwrap(),
            fitted: Vec::new(),
        };
        let size = fit(full.dimensions(), 30.0);
        let fitted = scaled_or_stretched(&full, size, |_, _| panic!("cannot scale"));
        loaded.keep(Some(fitted));
        let shown = loaded.shown(30.0);
        assert!(matches!(shown, Shown::Picture { img, draft: false, .. } if img.width() == 30));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn stretching_picks_whole_pixels_in_order() {
        let img = RgbaImage::from_fn(4, 2, |x, y| image::Rgba([x as u8, y as u8, 7, 255]));
        assert_eq!(nearest(&img, (4, 2)), img);
        let half = nearest(&img, (2, 1));
        assert_eq!(half.into_raw(), [0, 0, 7, 255, 2, 0, 7, 255]);
        let double = nearest(&img, (8, 4));
        assert_eq!(double.get_pixel(7, 3).0, [3, 1, 7, 255]);
    }
}
