//! Capture -> H.264 -> UDP worker for one stream session.
//!
//! The worker owns every GPU/MF resource and releases them before it exits.
//! The only shared state with the control thread is a handful of atomics and
//! the JSON sender, so a stalled capture call can never block `Link`.

use crossbeam_channel::Sender;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use windows::Win32::Media::MediaFoundation::{MFShutdown, MFStartup, MF_VERSION};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

use crate::logging;
use crate::model::MonitorInfo;
use crate::protocol::{b64_encode, PROTO_VERSION};

use super::capture::{CaptureError, Capturer, FrameConverter, STREAM_HEIGHT, STREAM_WIDTH};
use super::encoder::{EncodedFrame, Encoder, EncoderConfig};
use super::udp::VideoSender;
use super::{StreamId, BITRATE, FPS};

const GRAB_TIMEOUT_MS: u32 = 10;
const DECODER_POLL: Duration = Duration::from_millis(10);
const DECODER_READY_TIMEOUT: Duration = Duration::from_secs(8);
const START_IDR_RESEND_AFTER: Duration = Duration::from_millis(700);
const VIDEO_TIMEOUT_AFTER: Duration = Duration::from_secs(3);
const FIRST_IDR_LIMIT: Duration = Duration::from_secs(5);
const FRAME_INTERVAL: Duration = Duration::from_micros(1_000_000 / FPS as u64);
const IDR_RESTART_MIN_INTERVAL: Duration = Duration::from_millis(600);

pub struct SessionConfig {
    pub stream_id: StreamId,
    pub monitor: MonitorInfo,
    pub phone_ip: std::net::IpAddr,
    pub udp_port: u16,
    pub sender: Sender<Value>,
    pub stop: Arc<AtomicBool>,
    pub decoder_ready: Arc<AtomicBool>,
    pub force_idr: Arc<AtomicBool>,
    pub video_started: Arc<AtomicBool>,
    pub running: Arc<AtomicBool>,
}

#[derive(Debug, Clone, Copy)]
enum StopReason {
    CaptureError,
    MonitorLost,
    VideoTimeout,
    EncoderError,
    DecoderError,
}

impl StopReason {
    fn as_str(self) -> &'static str {
        match self {
            Self::CaptureError | Self::EncoderError => "capture_error",
            Self::MonitorLost => "monitor_lost",
            Self::VideoTimeout => "video_timeout",
            Self::DecoderError => "decoder_error",
        }
    }
}

pub fn spawn(config: SessionConfig) -> JoinHandle<()> {
    let running = Arc::clone(&config.running);
    let sender = config.sender.clone();
    let stream_id = config.stream_id;
    match thread::Builder::new()
        .name(format!("lanlink-stream-{stream_id}"))
        .spawn(move || run(config))
    {
        Ok(handle) => handle,
        Err(error) => {
            logging::error(&format!("could not spawn stream worker: {error}"));
            running.store(false, Ordering::Release);
            let _ = sender.try_send(json!({
                "v": PROTO_VERSION,
                "t": "stream_stop",
                "stream_id": stream_id,
                "reason": "capture_error",
                "keep_viewer": false
            }));
            thread::spawn(|| {})
        }
    }
}

fn run(config: SessionConfig) {
    // MF MFTs are COM objects. The worker is independent from the link thread,
    // so it initializes both COM and Media Foundation itself.
    let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
    let mf = unsafe { MFStartup(MF_VERSION, 0) }.is_ok();
    let result = if mf {
        run_session(&config)
    } else {
        logging::error("MFStartup failed for stream worker");
        Err(StopReason::EncoderError)
    };
    if let Err(reason) = result {
        if !config.stop.load(Ordering::Acquire) {
            logging::info(&format!(
                "stream {} stopping: {}",
                config.stream_id,
                reason.as_str()
            ));
            let _ = config.sender.try_send(json!({
                "v": PROTO_VERSION,
                "t": "stream_stop",
                "stream_id": config.stream_id,
                "reason": reason.as_str(),
                "keep_viewer": false
            }));
        }
    }
    if mf {
        let _ = unsafe { MFShutdown() };
    }
    if com {
        unsafe { CoUninitialize() };
    }
    config.running.store(false, Ordering::Release);
}

fn run_session(config: &SessionConfig) -> Result<(), StopReason> {
    let mut capturer = Capturer::new(&config.monitor.id)
        .map_err(|error| capture_reason(&error, "capture init"))?;

    let first = loop {
        if config.stop.load(Ordering::Acquire) {
            return Ok(());
        }
        match capturer.grab(100) {
            Ok(Some(frame)) => break frame,
            Ok(None) => continue,
            Err(error) => return Err(capture_reason(&error, "first frame")),
        }
    };

    let encoder_config = EncoderConfig {
        width: STREAM_WIDTH,
        height: STREAM_HEIGHT,
        fps: FPS,
        bitrate: BITRATE,
    };
    let mut encoder = start_encoder(&capturer, encoder_config)?;
    logging::info(if encoder.uses_gpu() {
        "stream: using hardware H.264 encoder MFT"
    } else {
        "stream: using software H.264 encoder MFT"
    });

    let mut converter = FrameConverter::new(
        capturer.device(),
        capturer.context(),
        first.width,
        first.height,
        first.format,
        first.rotation,
    )
    .map_err(|error| capture_reason(&error, "converter init"))?;
    if let Err(error) = converter.prepare(&first) {
        capturer.release();
        return Err(capture_reason(&error, "first frame copy"));
    }
    capturer.release();
    let first_nv12 = match converter.convert(0) {
        Ok(texture) => texture,
        Err(error) => return Err(capture_reason(&error, "first conversion")),
    };

    let video = VideoSender::new(config.phone_ip, config.udp_port).map_err(|error| {
        logging::error(&format!("could not bind UDP {}: {error}", config.stream_id));
        StopReason::CaptureError
    })?;

    // Encode the first frame as an IDR before advertising stream_start, so the
    // phone receives SPS/PPS immediately and there is a cached keyframe ready
    // for decoder_ready.
    let first_idr = encode_first_idr(&mut encoder, &mut converter, &first_nv12, &config.stop)?;
    let sps = encoder.sps().to_vec();
    let pps = encoder.pps().to_vec();
    if sps.is_empty() || pps.is_empty() {
        logging::error("encoder produced an IDR without SPS/PPS");
        return Err(StopReason::EncoderError);
    }

    let sent = config.sender.try_send(json!({
        "v": PROTO_VERSION,
        "t": "stream_start",
        "stream_id": config.stream_id,
        "monitor_id": config.monitor.id,
        "codec": "h264",
        "profile": "baseline",
        "width": STREAM_WIDTH,
        "height": STREAM_HEIGHT,
        "fps": FPS,
        "sps": b64_encode(&sps),
        "pps": b64_encode(&pps),
        "video_port": super::VIDEO_PORT
    }));
    if sent.is_err() {
        return Ok(());
    }

    let decoder_wait = Instant::now();
    while !config.decoder_ready.load(Ordering::Acquire) {
        if config.stop.load(Ordering::Acquire) {
            return Ok(());
        }
        if decoder_wait.elapsed() >= DECODER_READY_TIMEOUT {
            logging::error(&format!(
                "stream {}: decoder_ready timeout",
                config.stream_id
            ));
            return Err(StopReason::DecoderError);
        }
        thread::sleep(DECODER_POLL);
    }

    // The first IDR is cached above; sending it only now avoids filling the
    // phone's UDP socket before its MediaCodec exists.
    let mut wire_frame_id = 0u32;
    send_encoded(&video, config.stream_id, &mut wire_frame_id, &first_idr);

    let mut cached_keyframe = first_idr.data.clone();
    let mut first_idr_at = Some(Instant::now());
    let mut resent_startup_idr = false;
    let mut last_nv12 = first_nv12;
    let mut slot = 1usize;
    let started = Instant::now();
    let mut next_pts = 33_333u64;
    let mut last_submit: Option<Instant> = None;
    let mut last_restart: Option<Instant> = None;

    loop {
        if config.stop.load(Ordering::Acquire) {
            return Ok(());
        }

        if config.video_started.load(Ordering::Acquire) {
            first_idr_at = None;
        }
        if let Some(sent_at) = first_idr_at {
            let elapsed = sent_at.elapsed();
            if elapsed >= VIDEO_TIMEOUT_AFTER {
                logging::error(&format!(
                    "stream {}: video_started timeout",
                    config.stream_id
                ));
                return Err(StopReason::VideoTimeout);
            }
            if elapsed >= START_IDR_RESEND_AFTER && !resent_startup_idr {
                // Same access unit, fresh frame id: the phone may have missed
                // every fragment of the first transmission.
                let frame = EncodedFrame {
                    data: cached_keyframe.clone(),
                    keyframe: true,
                    pts_us: pts_now(&started, &mut next_pts),
                };
                send_encoded(&video, config.stream_id, &mut wire_frame_id, &frame);
                resent_startup_idr = true;
            }
        }

        if config.force_idr.swap(false, Ordering::AcqRel) && first_idr_at.is_none() {
            let now = Instant::now();
            let allowed = last_restart
                .map(|at| now.duration_since(at) >= IDR_RESTART_MIN_INTERVAL)
                .unwrap_or(true);
            if allowed {
                // NVIDIA's encoder MFT reports CODECAPI_AVEncVideoForceKeyFrame
                // as supported but ignores it, so a fresh encoder is the only
                // reliable way to get an IDR on demand. Recreate it and encode
                // the last captured frame as the new reference.
                encoder = start_encoder(&capturer, encoder_config)?;
                let frame =
                    encode_first_idr(&mut encoder, &mut converter, &last_nv12, &config.stop)?;
                logging::info(&format!(
                    "stream {}: restarted encoder for IDR (frame {})",
                    config.stream_id,
                    frame.data.len()
                ));
                cached_keyframe = frame.data.clone();
                send_encoded(&video, config.stream_id, &mut wire_frame_id, &frame);
                last_submit = Some(Instant::now());
                last_restart = Some(Instant::now());
            }
        }

        let mut captured_this_tick = false;
        match capturer.grab(GRAB_TIMEOUT_MS) {
            Ok(Some(frame)) => {
                let geometry_changed =
                    !converter.matches(frame.width, frame.height, frame.format, frame.rotation);
                if geometry_changed {
                    match FrameConverter::new(
                        capturer.device(),
                        capturer.context(),
                        frame.width,
                        frame.height,
                        frame.format,
                        frame.rotation,
                    ) {
                        Ok(next) => {
                            converter = next;
                            slot = 0;
                            encoder.request_keyframe();
                        }
                        Err(error) => {
                            capturer.release();
                            return Err(capture_reason(&error, "rotation change"));
                        }
                    }
                }
                if let Err(error) = converter.prepare(&frame) {
                    capturer.release();
                    return Err(capture_reason(&error, "frame copy"));
                }
                // Release the duplicated desktop frame before running video
                // processing/NVENC work. The GPU only has to finish the copy
                // into our private source texture, which avoids holding the
                // DXGI frame across encoder submissions (a known source of
                // driver stalls on some NVIDIA revisions).
                capturer.release();
                captured_this_tick = true;
                let texture = match converter.convert(slot) {
                    Ok(texture) => texture,
                    Err(error) => return Err(capture_reason(&error, "frame conversion")),
                };
                slot = (slot + 1) % 4;
                last_nv12 = texture;
                let due = geometry_changed
                    || last_submit
                        .map(|at| at.elapsed() >= FRAME_INTERVAL)
                        .unwrap_or(true);
                if due {
                    let pts = pts_now(&started, &mut next_pts);
                    match submit_frame(&mut encoder, &mut converter, &last_nv12, pts) {
                        Ok(true) => last_submit = Some(Instant::now()),
                        Ok(false) => {}
                        Err(reason) => return Err(reason),
                    }
                }
            }
            Ok(None) => {
                // Static desktop: keep polling the MFT so a forced IDR or an
                // in-flight frame can still be emitted.
            }
            Err(CaptureError::MonitorLost) => return Err(StopReason::MonitorLost),
            Err(CaptureError::DeviceLost) => return Err(StopReason::CaptureError),
            Err(error) => {
                logging::error(&format!("capture error: {error}"));
                return Err(StopReason::CaptureError);
            }
        }

        match encoder.poll() {
            Ok(frames) => {
                for frame in frames {
                    if frame.keyframe {
                        cached_keyframe = frame.data.clone();
                    }
                    send_encoded(&video, config.stream_id, &mut wire_frame_id, &frame);
                }
            }
            Err(error) => {
                logging::error(&format!("stream encoder output failed: {error}"));
                return Err(StopReason::EncoderError);
            }
        }

        if !captured_this_tick {
            // AcquireNextFrame already blocked for 10 ms; a tiny extra sleep
            // avoids a spin when the display is static and the MFT is idle.
            thread::sleep(Duration::from_millis(2));
        }
    }
}

fn start_encoder(capturer: &Capturer, config: EncoderConfig) -> Result<Encoder, StopReason> {
    match Encoder::new(capturer.device(), config, true) {
        Ok(encoder) => Ok(encoder),
        Err(hardware_error) => {
            logging::info(&format!(
                "hardware H.264 encoder unavailable ({hardware_error}); falling back to software"
            ));
            Encoder::new(capturer.device(), config, false).map_err(|software_error| {
                logging::error(&format!("no H.264 encoder MFT: {software_error}"));
                StopReason::EncoderError
            })
        }
    }
}

fn encode_first_idr(
    encoder: &mut Encoder,
    converter: &mut FrameConverter,
    texture: &windows::Win32::Graphics::Direct3D11::ID3D11Texture2D,
    stop: &AtomicBool,
) -> Result<EncodedFrame, StopReason> {
    let deadline = Instant::now() + FIRST_IDR_LIMIT;
    let mut pts = 0u64;
    loop {
        if stop.load(Ordering::Acquire) {
            return Err(StopReason::CaptureError);
        }
        if Instant::now() >= deadline {
            logging::error("encoder did not produce an initial IDR");
            return Err(StopReason::EncoderError);
        }
        encoder.request_keyframe();
        match submit_frame(encoder, converter, texture, pts) {
            Ok(_) => {}
            Err(reason) => return Err(reason),
        }
        pts = pts.saturating_add(1);
        for frame in encoder.poll().map_err(|error| {
            logging::error(&format!("initial encoder output failed: {error}"));
            StopReason::EncoderError
        })? {
            if frame.keyframe {
                return Ok(frame);
            }
        }
        thread::sleep(Duration::from_millis(5));
    }
}

/// Submits one frame through the path the encoder was initialized for: GPU
/// surface for the hardware MFT, CPU NV12 for the software fallback.
fn submit_frame(
    encoder: &mut Encoder,
    converter: &mut FrameConverter,
    texture: &windows::Win32::Graphics::Direct3D11::ID3D11Texture2D,
    pts_us: u64,
) -> Result<bool, StopReason> {
    let result = if encoder.uses_gpu() {
        encoder.submit(texture, pts_us)
    } else {
        match converter.read_nv12(texture) {
            Ok(frame) => encoder.submit_bytes(&frame, pts_us),
            Err(error) => {
                logging::error(&format!("NV12 readback failed: {error}"));
                return Err(StopReason::CaptureError);
            }
        }
    };
    result.map_err(|error| {
        logging::error(&format!("stream encoder input failed: {error}"));
        StopReason::EncoderError
    })
}

fn send_encoded(
    video: &VideoSender,
    stream_id: StreamId,
    wire_frame_id: &mut u32,
    frame: &EncodedFrame,
) {
    let result = video.send_au(
        stream_id,
        *wire_frame_id,
        frame.pts_us,
        frame.keyframe,
        &frame.data,
    );
    if let Err(error) = result {
        logging::error(&format!("video UDP send failed: {error}"));
    }
    *wire_frame_id = wire_frame_id.wrapping_add(1);
}

fn pts_now(started: &Instant, next_pts: &mut u64) -> u64 {
    let now = started.elapsed().as_micros() as u64;
    if now <= *next_pts {
        *next_pts = next_pts.saturating_add(1);
    } else {
        *next_pts = now;
    }
    *next_pts
}

fn capture_reason(error: &CaptureError, context: &str) -> StopReason {
    match error {
        CaptureError::MonitorLost => StopReason::MonitorLost,
        other => {
            logging::error(&format!("{context}: {other}"));
            StopReason::CaptureError
        }
    }
}
