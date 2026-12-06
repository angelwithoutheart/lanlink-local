//! Media Foundation H.264 encoder wrapper.
//!
//! Hardware MFTs are asynchronous (NVIDIA) while software MFTs are
//! synchronous. Both are driven by the same small surface: submit when input
//! is requested, then poll output access units.

use windows::core::Interface;
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Media::MediaFoundation::{
    eAVEncCommonRateControlMode_CBR, eAVEncH264VProfile_Base, eAVEncH264VProfile_High,
    eAVEncH264VProfile_Main, CODECAPI_AVEncCommonMeanBitRate, CODECAPI_AVEncCommonRateControlMode,
    CODECAPI_AVEncMPVDefaultBPictureCount, CODECAPI_AVEncMPVGOPSize,
    CODECAPI_AVEncVideoForceKeyFrame, CODECAPI_AVLowLatencyMode, ICodecAPI, IMFActivate,
    IMFAttributes, IMFDXGIDeviceManager, IMFMediaEventGenerator, IMFMediaType, IMFSample,
    IMFTransform, METransformHaveOutput, METransformNeedInput, MFCreateDXGIDeviceManager,
    MFCreateDXGISurfaceBuffer, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample,
    MFMediaType_Video, MFSampleExtension_CleanPoint, MFTEnumEx, MFVideoFormat_H264,
    MFVideoFormat_NV12, MFVideoInterlace_Progressive, MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG,
    MFT_ENUM_FLAG_ASYNCMFT, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SYNCMFT,
    MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
    MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES,
    MFT_REGISTER_TYPE_INFO, MF_EVENT_FLAG_NO_WAIT, MF_E_NOTACCEPTING, MF_E_NO_EVENTS_AVAILABLE,
    MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE, MF_MT_AVG_BITRATE,
    MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE,
    MF_MT_MPEG2_PROFILE, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE, MF_TRANSFORM_ASYNC,
    MF_TRANSFORM_ASYNC_UNLOCK,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Variant::VARIANT;

#[derive(Clone, Copy, Debug)]
pub struct EncoderConfig {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate: u32,
}

impl Default for EncoderConfig {
    fn default() -> Self {
        Self {
            width: super::capture::STREAM_WIDTH,
            height: super::capture::STREAM_HEIGHT,
            fps: 30,
            bitrate: 4_000_000,
        }
    }
}

#[derive(Debug)]
pub struct EncodedFrame {
    pub data: Vec<u8>,
    pub keyframe: bool,
    pub pts_us: u64,
}

pub struct Encoder {
    transform: IMFTransform,
    events: Option<IMFMediaEventGenerator>,
    codec: Option<ICodecAPI>,
    async_mode: bool,
    gpu: bool,
    need_input: bool,
    provides_samples: bool,
    output_buffer_size: u32,
    config: EncoderConfig,
    sps: Vec<u8>,
    pps: Vec<u8>,
    force_keyframe: bool,
    _manager: Option<IMFDXGIDeviceManager>,
}

impl Encoder {
    pub fn new(
        device: &windows::Win32::Graphics::Direct3D11::ID3D11Device,
        config: EncoderConfig,
        hardware: bool,
    ) -> Result<Self, String> {
        let input_info = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_NV12,
        };
        let output_info = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_H264,
        };
        let flags = if hardware {
            MFT_ENUM_FLAG(
                MFT_ENUM_FLAG_HARDWARE.0 | MFT_ENUM_FLAG_ASYNCMFT.0 | MFT_ENUM_FLAG_SYNCMFT.0,
            )
        } else {
            MFT_ENUM_FLAG_SYNCMFT
        };

        let mut raw: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count = 0u32;
        unsafe {
            MFTEnumEx(
                MFT_CATEGORY_VIDEO_ENCODER,
                flags,
                Some(&input_info),
                Some(&output_info),
                &mut raw,
                &mut count,
            )
            .map_err(|error| format!("MFTEnumEx failed: {error}"))?;
        }
        let mut activations = Vec::new();
        if !raw.is_null() {
            for index in 0..count as usize {
                unsafe {
                    if let Some(activation) = (*raw.add(index)).take() {
                        activations.push(activation);
                    }
                }
            }
            unsafe { CoTaskMemFree(Some(raw as *const _)) };
        }

        let mut last_error = String::from("no H.264 encoder MFT was found");
        for activation in activations {
            match Self::try_activation(device, config, &activation) {
                Ok(encoder) => return Ok(encoder),
                Err(error) => last_error = error,
            }
        }
        Err(last_error)
    }

    fn try_activation(
        device: &windows::Win32::Graphics::Direct3D11::ID3D11Device,
        config: EncoderConfig,
        activation: &IMFActivate,
    ) -> Result<Self, String> {
        let transform: IMFTransform = unsafe {
            activation
                .ActivateObject()
                .map_err(|error| format!("ActivateObject: {error}"))?
        };
        let attributes: IMFAttributes = unsafe {
            transform
                .GetAttributes()
                .map_err(|error| format!("GetAttributes: {error}"))?
        };
        let async_mode = unsafe {
            attributes
                .GetUINT32(&MF_TRANSFORM_ASYNC)
                .map(|value| value != 0)
                .unwrap_or(false)
        };
        if async_mode {
            unsafe {
                attributes
                    .SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)
                    .map_err(|error| format!("async unlock: {error}"))?;
            }
        }

        let mut reset_token = 0u32;
        let mut manager: Option<IMFDXGIDeviceManager> = None;
        let mut gpu = false;
        if async_mode {
            // Hardware MFTs that expose METransformNeedInput normally consume
            // GPU surfaces. Synchronous (software) MFTs reject the D3D manager
            // with E_NOTIMPL and are fed NV12 memory buffers instead.
            unsafe {
                MFCreateDXGIDeviceManager(&mut reset_token, &mut manager)
                    .map_err(|error| format!("MFCreateDXGIDeviceManager: {error}"))?;
            }
            let created = manager.ok_or_else(|| "no DXGI device manager".to_string())?;
            unsafe {
                created
                    .ResetDevice(device, reset_token)
                    .map_err(|error| format!("ResetDevice: {error}"))?;
                transform
                    .ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, created.as_raw() as usize)
                    .map_err(|error| format!("SET_D3D_MANAGER: {error}"))?;
            }
            manager = Some(created);
            gpu = true;
        }

        let output_type = make_output_type(&transform, config)?;
        let input_type = make_input_type(config)?;
        unsafe {
            transform
                .SetOutputType(0, &output_type, 0)
                .map_err(|error| format!("SetOutputType: {error}"))?;
            transform
                .SetInputType(0, &input_type, 0)
                .map_err(|error| format!("SetInputType: {error}"))?;
        }

        let codec: Option<ICodecAPI> = transform.cast().ok();
        if let Some(codec) = codec.as_ref() {
            configure_codec(codec, config);
        }

        let output_info = unsafe {
            transform
                .GetOutputStreamInfo(0)
                .map_err(|error| format!("GetOutputStreamInfo: {error}"))?
        };
        let provides_samples =
            output_info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0;
        let output_buffer_size = output_info.cbSize.max(1024 * 1024);

        unsafe {
            transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
                .map_err(|error| format!("BEGIN_STREAMING: {error}"))?;
            transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
                .map_err(|error| format!("START_OF_STREAM: {error}"))?;
        }

        let events: Option<IMFMediaEventGenerator> = if async_mode {
            Some(
                transform
                    .cast()
                    .map_err(|error| format!("async event generator: {error}"))?,
            )
        } else {
            None
        };

        Ok(Self {
            transform,
            events,
            codec,
            async_mode,
            gpu,
            need_input: false,
            provides_samples,
            output_buffer_size,
            config,
            sps: Vec::new(),
            pps: Vec::new(),
            force_keyframe: false,
            _manager: manager,
        })
    }

    pub fn uses_gpu(&self) -> bool {
        self.gpu
    }

    pub fn request_keyframe(&mut self) {
        self.force_keyframe = true;
    }

    pub fn sps(&self) -> &[u8] {
        &self.sps
    }

    pub fn pps(&self) -> &[u8] {
        &self.pps
    }

    /// Returns true when the frame was accepted by the MFT.
    pub fn submit(&mut self, texture: &ID3D11Texture2D, pts_us: u64) -> Result<bool, String> {
        if self.async_mode && !self.need_input {
            return Ok(false);
        }
        self.apply_forced_keyframe();
        let sample = create_sample(texture, pts_us, self.config.fps, self.force_keyframe)?;
        self.submit_sample(sample)
    }

    /// Software fallback: submit an NV12 frame that already lives in CPU
    /// memory. The buffer layout is the standard packed NV12 used by Media
    /// Foundation: full-resolution Y plane followed by interleaved UV.
    pub fn submit_bytes(&mut self, data: &[u8], pts_us: u64) -> Result<bool, String> {
        if self.async_mode && !self.need_input {
            return Ok(false);
        }
        let expected = (self.config.width as usize)
            .saturating_mul(self.config.height as usize)
            .saturating_mul(3)
            / 2;
        if data.len() < expected {
            return Err(format!(
                "NV12 frame is {} bytes, expected at least {expected}",
                data.len()
            ));
        }
        self.apply_forced_keyframe();
        let sample = create_memory_sample(
            &data[..expected],
            pts_us,
            self.config.fps,
            self.force_keyframe,
        )?;
        self.submit_sample(sample)
    }

    fn apply_forced_keyframe(&mut self) {
        if self.force_keyframe {
            if let Some(codec) = self.codec.as_ref() {
                let result = unsafe {
                    codec.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &VARIANT::from(true))
                };
                if let Err(error) = result {
                    crate::logging::info(&format!(
                        "encoder ForceKeyFrame rejected: {error}; using sample clean point"
                    ));
                }
            }
        }
    }

    fn submit_sample(&mut self, sample: IMFSample) -> Result<bool, String> {
        let result = unsafe { self.transform.ProcessInput(0, &sample, 0) };
        match result {
            Ok(()) => {
                if self.async_mode {
                    self.need_input = false;
                }
                self.force_keyframe = false;
                Ok(true)
            }
            Err(error) if self.async_mode && error.code() == MF_E_NOTACCEPTING => {
                // The MFT has not emitted METransformNeedInput yet. Drop this
                // attempt; the caller polls events and submits again.
                self.need_input = false;
                Ok(false)
            }
            Err(error) => Err(format!("ProcessInput: {error}")),
        }
    }

    pub fn poll(&mut self) -> Result<Vec<EncodedFrame>, String> {
        if self.async_mode {
            self.pump_events()
        } else {
            self.drain_outputs()
        }
    }

    fn pump_events(&mut self) -> Result<Vec<EncodedFrame>, String> {
        let mut frames = Vec::new();
        let Some(events) = self.events.clone() else {
            return Ok(frames);
        };
        loop {
            let event = match unsafe { events.GetEvent(MF_EVENT_FLAG_NO_WAIT) } {
                Ok(event) => event,
                Err(error) if error.code() == MF_E_NO_EVENTS_AVAILABLE => break,
                Err(error) => return Err(format!("GetEvent: {error}")),
            };
            let kind = unsafe {
                event
                    .GetType()
                    .map_err(|error| format!("event GetType: {error}"))?
            };
            if kind == METransformNeedInput.0 as u32 {
                self.need_input = true;
            } else if kind == METransformHaveOutput.0 as u32 {
                frames.extend(self.drain_outputs()?);
            }
        }
        Ok(frames)
    }

    fn drain_outputs(&mut self) -> Result<Vec<EncodedFrame>, String> {
        let mut frames = Vec::new();
        loop {
            let initial_sample = if self.provides_samples {
                None
            } else {
                Some(allocate_output_sample(self.output_buffer_size)?)
            };
            let mut buffers = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: std::mem::ManuallyDrop::new(initial_sample),
                dwStatus: 0,
                pEvents: std::mem::ManuallyDrop::new(None),
            }];
            let mut status = 0u32;
            let result = unsafe { self.transform.ProcessOutput(0, &mut buffers, &mut status) };
            let sample = unsafe { std::mem::ManuallyDrop::take(&mut buffers[0].pSample) };
            let _ = unsafe { std::mem::ManuallyDrop::take(&mut buffers[0].pEvents) };
            match result {
                Ok(()) => {
                    if let Some(sample) = sample {
                        if let Some(frame) = self.sample_to_frame(sample)? {
                            frames.push(frame);
                        }
                    }
                    if self.async_mode {
                        // Async MFTs signal one HaveOutput event per output
                        // sample; an extra ProcessOutput call returns
                        // E_UNEXPECTED on NVIDIA's encoder.
                        break;
                    }
                    // Synchronous MFTs can emit several access units.
                    continue;
                }
                Err(error) if error.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => break,
                Err(error) if error.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    self.negotiate_output_change()?;
                    continue;
                }
                Err(error) => return Err(format!("ProcessOutput: {error}")),
            }
        }
        Ok(frames)
    }

    fn negotiate_output_change(&mut self) -> Result<(), String> {
        for index in 0..8u32 {
            let output_type = match unsafe { self.transform.GetOutputAvailableType(0, index) } {
                Ok(output_type) => output_type,
                Err(error)
                    if error.code()
                        == windows::Win32::Media::MediaFoundation::MF_E_NO_MORE_TYPES =>
                {
                    break
                }
                Err(error) => return Err(format!("GetOutputAvailableType: {error}")),
            };
            let subtype = unsafe { output_type.GetGUID(&MF_MT_SUBTYPE) }.unwrap_or_default();
            if subtype == MFVideoFormat_H264 {
                unsafe {
                    self.transform
                        .SetOutputType(0, &output_type, 0)
                        .map_err(|error| format!("stream change SetOutputType: {error}"))?;
                }
                if let Ok(info) = unsafe { self.transform.GetOutputStreamInfo(0) } {
                    self.provides_samples =
                        info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0;
                    self.output_buffer_size = info.cbSize.max(1024 * 1024);
                }
                return Ok(());
            }
        }
        Err("encoder stream change without H.264 output type".into())
    }

    fn sample_to_frame(&mut self, sample: IMFSample) -> Result<Option<EncodedFrame>, String> {
        let buffer = unsafe {
            sample
                .ConvertToContiguousBuffer()
                .map_err(|error| format!("ConvertToContiguousBuffer: {error}"))?
        };
        let mut pointer: *mut u8 = std::ptr::null_mut();
        let mut length = 0u32;
        unsafe {
            buffer
                .Lock(&mut pointer, None, Some(&mut length))
                .map_err(|error| format!("buffer Lock: {error}"))?;
        }
        if pointer.is_null() || length == 0 {
            let _ = unsafe { buffer.Unlock() };
            return Ok(None);
        }
        let mut data = unsafe { std::slice::from_raw_parts(pointer, length as usize).to_vec() };
        let _ = unsafe { buffer.Unlock() };
        normalize_annex_b(&mut data);

        let mut keyframe = false;
        for nal in annex_b_nals(&data) {
            match nal.first().map(|byte| byte & 0x1f) {
                Some(7) => self.sps = nal.to_vec(),
                Some(8) => self.pps = nal.to_vec(),
                Some(5) => keyframe = true,
                _ => {}
            }
        }
        if keyframe {
            let mut with_parameters =
                Vec::with_capacity(data.len() + self.sps.len() + self.pps.len() + 12);
            if !self.sps.is_empty() {
                with_parameters.extend_from_slice(&[0, 0, 0, 1]);
                with_parameters.extend_from_slice(&self.sps);
            }
            if !self.pps.is_empty() {
                with_parameters.extend_from_slice(&[0, 0, 0, 1]);
                with_parameters.extend_from_slice(&self.pps);
            }
            with_parameters.extend_from_slice(&data);
            data = with_parameters;
        }
        let pts_us = unsafe { sample.GetSampleTime().unwrap_or(0) }.max(0) as u64;
        let _ = (self.config.width, self.config.height, self.config.fps);
        Ok(Some(EncodedFrame {
            data,
            keyframe,
            pts_us,
        }))
    }
}

fn make_output_type(
    transform: &IMFTransform,
    config: EncoderConfig,
) -> Result<IMFMediaType, String> {
    let mut last_error = String::new();
    for profile in [
        eAVEncH264VProfile_Base,
        eAVEncH264VProfile_Main,
        eAVEncH264VProfile_High,
    ] {
        let media_type = unsafe { MFCreateMediaType() }
            .map_err(|error| format!("MFCreateMediaType: {error}"))?;
        unsafe {
            media_type
                .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                .map_err(|error| format!("output major: {error}"))?;
            media_type
                .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)
                .map_err(|error| format!("output subtype: {error}"))?;
            media_type
                .SetUINT32(&MF_MT_AVG_BITRATE, config.bitrate)
                .map_err(|error| format!("output bitrate: {error}"))?;
            media_type
                .SetUINT32(&MF_MT_MPEG2_PROFILE, profile.0 as u32)
                .map_err(|error| format!("output profile: {error}"))?;
            media_type
                .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
                .map_err(|error| format!("output interlace: {error}"))?;
            media_type
                .SetUINT64(
                    &MF_MT_FRAME_SIZE,
                    ((config.width as u64) << 32) | config.height as u64,
                )
                .map_err(|error| format!("output size: {error}"))?;
            media_type
                .SetUINT64(&MF_MT_FRAME_RATE, ((config.fps as u64) << 32) | 1)
                .map_err(|error| format!("output rate: {error}"))?;
            media_type
                .SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1)
                .map_err(|error| format!("output aspect: {error}"))?;
            if transform.SetOutputType(0, &media_type, 0).is_ok() {
                return Ok(media_type);
            }
            last_error = format!("encoder rejected profile {}", profile.0);
        }
    }
    Err(last_error)
}

fn make_input_type(config: EncoderConfig) -> Result<IMFMediaType, String> {
    let media_type =
        unsafe { MFCreateMediaType() }.map_err(|error| format!("MFCreateMediaType: {error}"))?;
    unsafe {
        media_type
            .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .map_err(|error| format!("input major: {error}"))?;
        media_type
            .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)
            .map_err(|error| format!("input subtype: {error}"))?;
        media_type
            .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
            .map_err(|error| format!("input interlace: {error}"))?;
        media_type
            .SetUINT64(
                &MF_MT_FRAME_SIZE,
                ((config.width as u64) << 32) | config.height as u64,
            )
            .map_err(|error| format!("input size: {error}"))?;
        media_type
            .SetUINT64(&MF_MT_FRAME_RATE, ((config.fps as u64) << 32) | 1)
            .map_err(|error| format!("input rate: {error}"))?;
        media_type
            .SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1)
            .map_err(|error| format!("input aspect: {error}"))?;
    }
    Ok(media_type)
}

fn configure_codec(codec: &ICodecAPI, config: EncoderConfig) {
    unsafe {
        let _ = codec.SetValue(
            &CODECAPI_AVEncCommonRateControlMode,
            &VARIANT::from(eAVEncCommonRateControlMode_CBR.0 as u32),
        );
        let _ = codec.SetValue(
            &CODECAPI_AVEncCommonMeanBitRate,
            &VARIANT::from(config.bitrate),
        );
        let _ = codec.SetValue(&CODECAPI_AVLowLatencyMode, &VARIANT::from(true));
        let _ = codec.SetValue(
            &CODECAPI_AVEncMPVGOPSize,
            &VARIANT::from(config.fps.max(1) * 2),
        );
        let _ = codec.SetValue(&CODECAPI_AVEncMPVDefaultBPictureCount, &VARIANT::from(0u32));
    }
}

fn create_sample(
    texture: &ID3D11Texture2D,
    pts_us: u64,
    fps: u32,
    clean_point: bool,
) -> Result<IMFSample, String> {
    let buffer = unsafe {
        MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, texture, 0, false)
            .map_err(|error| format!("MFCreateDXGISurfaceBuffer: {error}"))?
    };
    let sample = unsafe { MFCreateSample() }.map_err(|error| format!("MFCreateSample: {error}"))?;
    unsafe {
        sample
            .AddBuffer(&buffer)
            .map_err(|error| format!("AddBuffer: {error}"))?;
        sample
            .SetSampleTime((pts_us as i64).max(0))
            .map_err(|error| format!("SetSampleTime: {error}"))?;
        sample
            .SetSampleDuration(1_000_000 / fps.max(1) as i64)
            .map_err(|error| format!("SetSampleDuration: {error}"))?;
        if clean_point {
            sample
                .SetUINT32(&MFSampleExtension_CleanPoint, 1)
                .map_err(|error| format!("Set CleanPoint: {error}"))?;
        }
    }
    Ok(sample)
}

fn create_memory_sample(
    data: &[u8],
    pts_us: u64,
    fps: u32,
    clean_point: bool,
) -> Result<IMFSample, String> {
    let buffer = unsafe { MFCreateMemoryBuffer(data.len() as u32) }
        .map_err(|error| format!("MFCreateMemoryBuffer(input): {error}"))?;
    let mut pointer: *mut u8 = std::ptr::null_mut();
    unsafe {
        buffer
            .Lock(&mut pointer, None, None)
            .map_err(|error| format!("input buffer Lock: {error}"))?;
        if pointer.is_null() {
            let _ = buffer.Unlock();
            return Err("input buffer Lock returned a null pointer".into());
        }
        std::ptr::copy_nonoverlapping(data.as_ptr(), pointer, data.len());
        buffer
            .SetCurrentLength(data.len() as u32)
            .map_err(|error| format!("input SetCurrentLength: {error}"))?;
        let _ = buffer.Unlock();
    }
    let sample = unsafe { MFCreateSample() }.map_err(|error| format!("MFCreateSample: {error}"))?;
    unsafe {
        sample
            .AddBuffer(&buffer)
            .map_err(|error| format!("AddBuffer(input): {error}"))?;
        sample
            .SetSampleTime((pts_us as i64).max(0))
            .map_err(|error| format!("SetSampleTime: {error}"))?;
        sample
            .SetSampleDuration(1_000_000 / fps.max(1) as i64)
            .map_err(|error| format!("SetSampleDuration: {error}"))?;
        if clean_point {
            sample
                .SetUINT32(&MFSampleExtension_CleanPoint, 1)
                .map_err(|error| format!("Set CleanPoint: {error}"))?;
        }
    }
    Ok(sample)
}

fn allocate_output_sample(size: u32) -> Result<IMFSample, String> {
    let buffer = unsafe { MFCreateMemoryBuffer(size) }
        .map_err(|error| format!("MFCreateMemoryBuffer: {error}"))?;
    let sample = unsafe { MFCreateSample() }.map_err(|error| format!("MFCreateSample: {error}"))?;
    unsafe {
        sample
            .AddBuffer(&buffer)
            .map_err(|error| format!("AddBuffer(output): {error}"))?;
    }
    Ok(sample)
}

fn annex_b_nals(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut index = 0;
    while index + 3 <= data.len() {
        if data[index] == 0 && data[index + 1] == 0 {
            if data[index + 2] == 1 {
                starts.push((index, 3));
                index += 3;
                continue;
            }
            if index + 4 <= data.len() && data[index + 2] == 0 && data[index + 3] == 1 {
                starts.push((index, 4));
                index += 4;
                continue;
            }
        }
        index += 1;
    }
    let mut nals = Vec::new();
    for (position, (start, prefix)) in starts.iter().enumerate() {
        let begin = start + prefix;
        let end = starts
            .get(position + 1)
            .map(|(next, _)| *next)
            .unwrap_or(data.len());
        if begin < end {
            nals.push(&data[begin..end]);
        }
    }
    nals
}

fn normalize_annex_b(data: &mut Vec<u8>) {
    if data.len() < 5 {
        return;
    }
    if data[0] == 0 && data[1] == 0 && (data[2] == 1 || (data[2] == 0 && data[3] == 1)) {
        return;
    }
    // Some MFTs return AVCC (4-byte big-endian length prefixes).
    let declared = u32::from_be_bytes([data[0], data[1], data[2], data[3]]) as usize;
    if declared == 0 || declared + 4 > data.len() {
        return;
    }
    let mut converted = Vec::with_capacity(data.len() + 16);
    let mut offset = 0;
    while offset + 4 <= data.len() {
        let length = u32::from_be_bytes([
            data[offset],
            data[offset + 1],
            data[offset + 2],
            data[offset + 3],
        ]) as usize;
        if length == 0 || offset + 4 + length > data.len() {
            return;
        }
        converted.extend_from_slice(&[0, 0, 0, 1]);
        converted.extend_from_slice(&data[offset + 4..offset + 4 + length]);
        offset += 4 + length;
    }
    if offset == data.len() && !converted.is_empty() {
        *data = converted;
    }
}
