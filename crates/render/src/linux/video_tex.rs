//! Linux decoder for embedded MP4 `.tex` video textures, on libmpv's software render API
//! ([`frame_video::SoftwareVideo`]).
//!
//! Each player has one worker thread. The renderer's scene clock (`time_sec`) is the master, as
//! with the Windows Media Foundation decoder: the video loops at `time_sec % duration`, stops
//! when the clock stops, and is re-synchronised when it drifts. While the clock advances mpv
//! plays on its own and small drift is absorbed by a speed change, so live playback does not seek.
//! A first request beyond 0.25 s (offline rendering) seeks exactly and is waited for.

use std::cell::Cell;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use frame_video::{MpvLibrary, SoftwareVideo};

use crate::{GpuContext, GpuTexture};

/// The clock counts as stopped when it has not advanced for this long.
const CLOCK_IDLE: Duration = Duration::from_millis(250);
/// Drift below this is ignored.
const DRIFT_IGNORE: f64 = 0.04;
/// Drift above this is corrected by seeking.
const DRIFT_SEEK: f64 = 0.5;
/// Minimum time between drift checks, and the settling time after a seek.
const DRIFT_PERIOD: Duration = Duration::from_millis(500);
/// How long [`VideoTexturePlayer::upload_ready`] waits for an offline seek.
const SYNC_TIMEOUT: Duration = Duration::from_millis(2500);

/// State shared with the worker.
#[derive(Default)]
struct Slot {
    target_time_sec: f64,
    /// When the clock last moved forward.
    advanced_at: Option<Instant>,
    sync_request_seq: u64,
    completed_sync_seq: u64,
    latest_frame: Option<Vec<u8>>,
    recycle_frame: Option<Vec<u8>>,
    /// mpv signalled a render update.
    dirty: bool,
    /// The renderer sent a new time.
    requested: bool,
    stop: bool,
}

#[derive(Default)]
struct Shared {
    slot: Mutex<Slot>,
    wake: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Slot> {
        self.slot.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Frame geometry reported by the worker once the video is open.
#[derive(Clone, Copy)]
struct Geometry {
    width: u32,
    height: u32,
    stride: u32,
}

/// Looping in-memory MP4 video texture decoder. Audio in the file is not decoded, matching the
/// Windows player.
pub struct VideoTexturePlayer {
    geometry: Geometry,
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
    has_presented_frame: Cell<bool>,
    pending_sync_req: Cell<Option<u64>>,
}

impl Drop for VideoTexturePlayer {
    fn drop(&mut self) {
        self.shared.lock().stop = true;
        self.shared.wake.notify_all();
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

/// Loads `libmpv` once for all video textures.
fn library() -> Result<Arc<MpvLibrary>, String> {
    static LIBRARY: OnceLock<Result<Arc<MpvLibrary>, String>> = OnceLock::new();
    LIBRARY
        .get_or_init(|| MpvLibrary::load(None).map_err(|e| e.to_string()))
        .clone()
}

impl VideoTexturePlayer {
    /// Opens `mp4_bytes` on a worker thread and uploads its first frame into a new
    /// [`GpuTexture`].
    ///
    /// # Errors
    ///
    /// Fails when `libmpv` is not installed or the bytes are not a decodable MP4 video.
    pub fn from_mp4_bytes(
        gpu: &GpuContext,
        mp4_bytes: &[u8],
        flags_raw: u32,
        label: &str,
    ) -> Result<(Self, GpuTexture), String> {
        if mp4_bytes.len() < 16 {
            return Err("MP4 buffer too small".to_string());
        }
        let lib = library()?;
        let owned = mp4_bytes.to_vec();
        let shared = Arc::new(Shared::default());
        let worker_shared = Arc::clone(&shared);
        let (init_tx, init_rx) = std::sync::mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("frame-vidtex-dec".to_string())
            .spawn(move || run_worker(&lib, owned, &worker_shared, &init_tx))
            .map_err(|e| format!("spawn video texture decode thread failed: {e}"))?;

        let (geometry, first_frame) = match init_rx
            .recv()
            .map_err(|_| "video texture decode worker exited during init".to_string())
            .and_then(|r| r)
        {
            Ok(v) => v,
            Err(e) => {
                let _ = worker.join();
                return Err(e);
            }
        };

        let texture =
            GpuTexture::video_target(gpu, geometry.width, geometry.height, flags_raw, label);
        let player = Self {
            geometry,
            shared,
            worker: Some(worker),
            has_presented_frame: Cell::new(false),
            pending_sync_req: Cell::new(None),
        };
        player.upload_frame(gpu, &texture, first_frame);
        Ok((player, texture))
    }

    /// Video frame width in pixels.
    #[must_use]
    pub const fn width(&self) -> u32 {
        self.geometry.width
    }

    /// Video frame height in pixels.
    #[must_use]
    pub const fn height(&self) -> u32 {
        self.geometry.height
    }

    /// Passes the scene clock to the worker without blocking.
    pub fn request_time(&self, time_sec: f32) {
        let first_call = !self.has_presented_frame.replace(true);
        let time = f64::from(time_sec.max(0.0));
        let mut slot = self.shared.lock();
        if time > slot.target_time_sec + 1e-4 {
            slot.advanced_at = Some(Instant::now());
        }
        slot.target_time_sec = time;
        slot.requested = true;
        if first_call && time > 0.25 {
            slot.sync_request_seq += 1;
            self.pending_sync_req.set(Some(slot.sync_request_seq));
        } else {
            self.pending_sync_req.set(None);
        }
        drop(slot);
        self.shared.wake.notify_all();
    }

    /// Uploads the newest decoded frame into `target`. Only blocks for the exact seek requested
    /// by a first [`Self::request_time`] far from zero.
    pub fn upload_ready(
        &self,
        gpu: &GpuContext,
        _encoder: &mut wgpu::CommandEncoder,
        target: &GpuTexture,
    ) {
        let frame = {
            let mut slot = self.shared.lock();
            if let Some(request) = self.pending_sync_req.take() {
                slot = self
                    .shared
                    .wake
                    .wait_timeout_while(slot, SYNC_TIMEOUT, |s| {
                        s.completed_sync_seq != request && !s.stop
                    })
                    .unwrap_or_else(PoisonError::into_inner)
                    .0;
            }
            slot.latest_frame.take()
        };
        if let Some(frame) = frame {
            self.upload_frame(gpu, target, frame);
        }
    }

    fn upload_frame(&self, gpu: &GpuContext, target: &GpuTexture, frame: Vec<u8>) {
        let Geometry {
            width,
            height,
            stride,
        } = self.geometry;
        if frame.len() >= stride as usize * height as usize {
            gpu.queue().write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &target.texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                &frame,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(stride),
                    rows_per_image: Some(height),
                },
                wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
            );
        }
        self.shared.lock().recycle_frame = Some(frame);
    }
}

type InitResult = Result<(Geometry, Vec<u8>), String>;

/// Renders the current frame into a recycled buffer.
fn grab(video: &mut SoftwareVideo, shared: &Shared) -> Option<Vec<u8>> {
    let mut buffer = shared.lock().recycle_frame.take().unwrap_or_default();
    buffer.clear();
    buffer.extend_from_slice(video.render()?);
    Some(buffer)
}

fn run_worker(
    lib: &Arc<MpvLibrary>,
    mp4_bytes: Vec<u8>,
    shared: &Arc<Shared>,
    init_tx: &std::sync::mpsc::SyncSender<InitResult>,
) {
    // A weak reference: the callback must not keep the state alive.
    let weak = Arc::downgrade(shared);
    let opened = SoftwareVideo::open(lib, &mp4_bytes, move || {
        if let Some(shared) = weak.upgrade() {
            shared.lock().dirty = true;
            shared.wake.notify_all();
        }
    });
    drop(mp4_bytes);
    let mut video = match opened {
        Ok(video) => video,
        Err(e) => {
            let _ = init_tx.send(Err(e.to_string()));
            return;
        }
    };
    let Some(first) = grab(&mut video, shared) else {
        let _ = init_tx.send(Err("cannot render the first video frame".to_string()));
        return;
    };
    let geometry = Geometry {
        width: video.width(),
        height: video.height(),
        stride: video.stride() as u32,
    };
    let _ = init_tx.send(Ok((geometry, first)));

    let duration = video.duration();
    let mut playing = false;
    let mut handled_sync = 0;
    let mut checked_at = Instant::now();
    let mut stopped_at_time = 0.0;

    loop {
        let (target, advancing, sync, dirty) = {
            let slot = shared.lock();
            let mut slot = shared
                .wake
                .wait_timeout_while(slot, Duration::from_millis(100), |s| {
                    !(s.stop || s.dirty || s.requested)
                })
                .unwrap_or_else(PoisonError::into_inner)
                .0;
            if slot.stop {
                return;
            }
            slot.requested = false;
            (
                slot.target_time_sec,
                slot.advanced_at.is_some_and(|at| at.elapsed() < CLOCK_IDLE),
                (slot.sync_request_seq != handled_sync).then_some(slot.sync_request_seq),
                std::mem::take(&mut slot.dirty),
            )
        };
        let wanted = wrap_loop_time(target, duration);

        if let Some(request) = sync {
            video.set_paused(true);
            playing = false;
            seek_and_wait(&mut video, wanted);
            let _ = video.update();
            let frame = grab(&mut video, shared);
            handled_sync = request;
            stopped_at_time = wanted;
            checked_at = Instant::now();
            let mut slot = shared.lock();
            slot.latest_frame = frame;
            // A single jump is not a running clock.
            slot.advanced_at = None;
            slot.completed_sync_seq = request;
            drop(slot);
            shared.wake.notify_all();
            continue;
        }

        if advancing != playing {
            playing = advancing;
            video.set_speed(1.0);
            video.set_paused(!playing);
            stopped_at_time = wanted;
        }
        if checked_at.elapsed() >= DRIFT_PERIOD && !video.is_seeking() {
            if playing {
                checked_at = Instant::now();
                if let Some(position) = video.position() {
                    let drift = loop_difference(wanted, position, duration);
                    if drift.abs() > DRIFT_SEEK {
                        video.set_speed(1.0);
                        video.seek(wanted);
                    } else {
                        video.set_speed(correction_speed(drift));
                    }
                }
            } else if loop_difference(wanted, stopped_at_time, duration).abs() > DRIFT_SEEK {
                // The clock jumped while stopped.
                checked_at = Instant::now();
                stopped_at_time = wanted;
                video.seek(wanted);
            }
        }

        if (dirty || playing)
            && video.update()
            && let Some(frame) = grab(&mut video, shared)
        {
            shared.lock().latest_frame = Some(frame);
        }
    }
}

/// Seeks while paused and waits until the new frame is available.
fn seek_and_wait(video: &mut SoftwareVideo, seconds: f64) {
    video.seek(seconds);
    let deadline = Instant::now() + SYNC_TIMEOUT;
    let mut new_frame = false;
    while Instant::now() < deadline {
        if video.update() {
            new_frame = true;
            // mpv holds the next frame back until this one is taken, or a timeout passes.
            let _ = video.render();
        }
        if new_frame && !video.is_seeking() {
            break;
        }
        thread::sleep(Duration::from_millis(2));
    }
}

/// Maps monotonically increasing playback time into `[0, duration_sec)`.
fn wrap_loop_time(time_sec: f64, duration_sec: f64) -> f64 {
    let time = time_sec.max(0.0);
    if duration_sec > 1e-3 {
        time.rem_euclid(duration_sec)
    } else {
        time
    }
}

/// Signed distance `wanted - position` the short way around the loop.
fn loop_difference(wanted: f64, position: f64, duration: f64) -> f64 {
    let difference = wanted - position;
    if duration > 1e-3 {
        (difference + duration / 2.0).rem_euclid(duration) - duration / 2.0
    } else {
        difference
    }
}

/// Playback speed that absorbs `drift` seconds within a few seconds.
fn correction_speed(drift: f64) -> f64 {
    if drift.abs() < DRIFT_IGNORE {
        1.0
    } else {
        1.0 + (drift * 0.5).clamp(-0.1, 0.1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::GpuContextConfig;

    #[test]
    fn loop_time_and_drift_wrap_around_the_duration() {
        assert!((wrap_loop_time(16.5, 16.0) - 0.5).abs() < 1e-9);
        assert!((wrap_loop_time(5.0, 0.0) - 5.0).abs() < 1e-9);
        assert!((loop_difference(0.1, 9.9, 10.0) - 0.2).abs() < 1e-9);
        assert!((loop_difference(9.9, 0.1, 10.0) + 0.2).abs() < 1e-9);
        assert!((loop_difference(5.0, 4.0, 0.0) - 1.0).abs() < 1e-9);
        assert!((correction_speed(0.01) - 1.0).abs() < 1e-9);
        assert!((correction_speed(0.1) - 1.05).abs() < 1e-9);
        assert!((correction_speed(-3.0) - 0.9).abs() < 1e-9);
    }

    fn headless() -> Option<GpuContext> {
        let config = GpuContextConfig {
            allow_software_fallback: true,
            ..GpuContextConfig::default()
        };
        let instance = GpuContext::create_instance(config);
        GpuContext::new(instance, None, config).ok()
    }

    fn read_back(gpu: &GpuContext, texture: &GpuTexture) -> Vec<u8> {
        let (width, height) = texture.texture_size;
        let row = (width * 4).next_multiple_of(256);
        let buffer = gpu.device().create_buffer(&wgpu::BufferDescriptor {
            label: Some("vidtex-readback"),
            size: u64::from(row) * u64::from(height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        // The render-target usage allows no copy source, so sample it into a copyable texture.
        let copy = blit_to_copyable(gpu, texture);
        let mut encoder = gpu.device().create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            copy.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row),
                    rows_per_image: Some(height),
                },
            },
            copy.size(),
        );
        gpu.queue().submit([encoder.finish()]);
        buffer.map_async(wgpu::MapMode::Read, .., |r| r.unwrap());
        gpu.device()
            .poll(wgpu::PollType::wait_indefinitely())
            .unwrap();
        let data = buffer.get_mapped_range(..).expect("mapped");
        data.chunks(row as usize)
            .flat_map(|r| &r[..width as usize * 4])
            .copied()
            .collect()
    }

    fn blit_to_copyable(gpu: &GpuContext, texture: &GpuTexture) -> wgpu::Texture {
        let device = gpu.device();
        let copy = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("vidtex-copy"),
            size: texture.texture.size(),
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: None,
            source: wgpu::ShaderSource::Wgsl(
                "@group(0) @binding(0) var t: texture_2d<f32>;
                 @vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
                     return vec4<f32>(f32((i << 1u) & 2u) * 2.0 - 1.0,
                                      1.0 - f32(i & 2u) * 2.0, 0.0, 1.0);
                 }
                 @fragment fn fs(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
                     return textureLoad(t, vec2<i32>(p.xy), 0);
                 }"
                .into(),
            ),
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: None,
            layout: None,
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::TextureFormat::Rgba8Unorm.into())],
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&texture.view),
            }],
        });
        let view = copy.create_view(&Default::default());
        let mut encoder = device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations::default(),
                })],
                ..Default::default()
            });
            pass.set_pipeline(&pipeline);
            pass.set_bind_group(0, &bind_group, &[]);
            pass.draw(0..3, 0..1);
        }
        gpu.queue().submit([encoder.finish()]);
        copy
    }

    fn save(name: &str, texture: &GpuTexture, pixels: &[u8]) {
        let Some(dir) = std::env::var_os("FRAME_VIDEO_TEXTURE_DUMP") else {
            return;
        };
        let (width, height) = texture.texture_size;
        image::save_buffer(
            std::path::Path::new(&dir).join(name),
            pixels,
            width,
            height,
            image::ExtendedColorType::Rgba8,
        )
        .unwrap();
    }

    fn difference(a: &[u8], b: &[u8]) -> f64 {
        let total: u64 = a
            .iter()
            .zip(b)
            .map(|(x, y)| u64::from(x.abs_diff(*y)))
            .sum();
        total as f64 / a.len() as f64
    }

    fn frame(gpu: &GpuContext, player: &VideoTexturePlayer, target: &GpuTexture, time: f32) {
        player.request_time(time);
        let mut encoder = gpu.device().create_command_encoder(&Default::default());
        player.upload_ready(gpu, &mut encoder, target);
        gpu.queue().submit([encoder.finish()]);
    }

    #[test]
    fn rejects_data_that_is_not_an_mp4_video() {
        let Some(gpu) = headless() else {
            eprintln!("SKIPPED: no GPU adapter");
            return;
        };
        let playlist = b"#EXTM3U\n#EXTINF:1,\n/etc/hostname\n";
        for bytes in [&[0u8; 4][..], &[7u8; 4096][..], &playlist[..]] {
            assert!(VideoTexturePlayer::from_mp4_bytes(&gpu, bytes, 0, "bad").is_err());
        }
    }

    /// Needs `tests/fixtures/linux/media/loop-1080p.mp4` (not committed) and `libmpv`.
    #[test]
    fn decodes_the_fixture_follows_the_clock_and_pauses() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/fixtures/linux/media/loop-1080p.mp4"
        );
        let Ok(mp4) = std::fs::read(path) else {
            eprintln!("SKIPPED: {path} is missing");
            return;
        };
        let (Some(gpu), Ok(_)) = (headless(), library()) else {
            eprintln!("SKIPPED: no GPU adapter or libmpv");
            return;
        };
        let (player, texture) =
            VideoTexturePlayer::from_mp4_bytes(&gpu, &mp4, 0, "fixture").unwrap();
        assert_eq!((player.width(), player.height()), (1920, 1080));
        let first = read_back(&gpu, &texture);
        save("first.png", &texture, &first);
        assert!(first.chunks(4).all(|p| p[3] == 255));
        assert!(
            first.iter().step_by(4).any(|&r| r != first[0]),
            "flat frame"
        );

        // Live playback at 30 Hz for 2 s.
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(2) {
            frame(&gpu, &player, &texture, start.elapsed().as_secs_f32());
            thread::sleep(Duration::from_millis(33));
        }
        let live = read_back(&gpu, &texture);
        save("live-2s.png", &texture, &live);
        assert!(difference(&first, &live) > 1.0, "the video did not move");

        // A stopped clock stops the video.
        frame(&gpu, &player, &texture, 2.0);
        thread::sleep(Duration::from_millis(600));
        frame(&gpu, &player, &texture, 2.0);
        let paused = read_back(&gpu, &texture);
        thread::sleep(Duration::from_millis(500));
        frame(&gpu, &player, &texture, 2.0);
        assert!(difference(&paused, &read_back(&gpu, &texture)) < 0.01);

        // Offline renders are exact, repeatable and wrap around the loop.
        let at = |time: f32| {
            let (player, texture) =
                VideoTexturePlayer::from_mp4_bytes(&gpu, &mp4, 0, "offline").unwrap();
            let begin = Instant::now();
            frame(&gpu, &player, &texture, time);
            eprintln!("offline seek to {time} took {:?}", begin.elapsed());
            let pixels = read_back(&gpu, &texture);
            save(&format!("at-{time}.png"), &texture, &pixels);
            pixels
        };
        let duration = {
            let video = SoftwareVideo::open(&library().unwrap(), &mp4, || {}).unwrap();
            video.duration() as f32
        };
        let early = at(2.0);
        assert!(
            difference(&early, &at(2.0)) < 0.01,
            "seek is not repeatable"
        );
        assert!(difference(&early, &at(2.0 + duration)) < 0.5, "loop wrap");
        assert!(difference(&early, &at(3.5)) > 1.0);
    }
}
