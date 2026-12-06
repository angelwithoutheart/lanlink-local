//! DXGI Desktop Duplication capture with GPU BGRA -> NV12 conversion and
//! cursor compositing.
//!
//! The capture device is created lazily when a stream starts and dropped with
//! the pipeline. Nothing in this module is initialized while the PC is idle.

use windows::core::{Interface, BOOL, PCSTR};
use windows::Win32::Foundation::{FreeLibrary, HMODULE, RECT};
use windows::Win32::Graphics::Direct3D::{
    ID3DBlob, D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_10_1,
    D3D_FEATURE_LEVEL_11_0,
};
use windows::Win32::Graphics::Direct3D10::ID3D10Multithread;
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Buffer, ID3D11Device, ID3D11DeviceContext, ID3D11InputLayout,
    ID3D11PixelShader, ID3D11RenderTargetView, ID3D11SamplerState, ID3D11ShaderResourceView,
    ID3D11Texture2D, ID3D11VertexShader, ID3D11VideoContext, ID3D11VideoDevice,
    ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator, ID3D11VideoProcessorInputView,
    ID3D11VideoProcessorOutputView, D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE,
    D3D11_BIND_VERTEX_BUFFER, D3D11_BLEND_DESC, D3D11_BLEND_INV_SRC_ALPHA, D3D11_BLEND_ONE,
    D3D11_BLEND_OP_ADD, D3D11_BLEND_SRC_ALPHA, D3D11_COMPARISON_NEVER, D3D11_CPU_ACCESS_READ,
    D3D11_CPU_ACCESS_WRITE, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
    D3D11_CULL_NONE, D3D11_FILL_SOLID, D3D11_FILTER_MIN_MAG_MIP_LINEAR, D3D11_INPUT_ELEMENT_DESC,
    D3D11_INPUT_PER_VERTEX_DATA, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_MAP_WRITE_DISCARD,
    D3D11_RASTERIZER_DESC, D3D11_RESOURCE_MISC_SHARED, D3D11_SAMPLER_DESC, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC, D3D11_TEXTURE_ADDRESS_CLAMP, D3D11_USAGE_DEFAULT, D3D11_USAGE_DYNAMIC,
    D3D11_USAGE_STAGING, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_CONTENT_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_ROTATION_180, D3D11_VIDEO_PROCESSOR_ROTATION_270,
    D3D11_VIDEO_PROCESSOR_ROTATION_90, D3D11_VIDEO_PROCESSOR_ROTATION_IDENTITY,
    D3D11_VIDEO_PROCESSOR_STREAM, D3D11_VIDEO_USAGE_PLAYBACK_NORMAL, D3D11_VIEWPORT,
    D3D11_VPIV_DIMENSION_TEXTURE2D, D3D11_VPOV_DIMENSION_TEXTURE2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_MODE_ROTATION, DXGI_MODE_ROTATION_IDENTITY,
    DXGI_MODE_ROTATION_ROTATE180, DXGI_MODE_ROTATION_ROTATE270, DXGI_MODE_ROTATION_ROTATE90,
    DXGI_RATIONAL,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput1,
    IDXGIOutputDuplication, IDXGIResource, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_DEVICE_REMOVED,
    DXGI_ERROR_INVALID_CALL, DXGI_ERROR_NOT_FOUND, DXGI_ERROR_WAIT_TIMEOUT,
    DXGI_OUTDUPL_FRAME_INFO, DXGI_OUTDUPL_POINTER_SHAPE_INFO,
    DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR, DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR,
    DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME, DXGI_OUTPUT_DESC,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

pub const STREAM_WIDTH: u32 = 1280;
pub const STREAM_HEIGHT: u32 = 720;
const NV12_SLOTS: usize = 4;

#[derive(Debug)]
pub enum CaptureError {
    MonitorLost,
    DeviceLost,
    Failed(String),
}

impl std::fmt::Display for CaptureError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MonitorLost => f.write_str("monitor is no longer available"),
            Self::DeviceLost => f.write_str("graphics device was removed"),
            Self::Failed(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for CaptureError {}

fn failed(context: &str, error: windows::core::Error) -> CaptureError {
    CaptureError::Failed(format!("{context}: {error}"))
}

fn wide_eq(name: &[u16], value: &str) -> bool {
    let mut length = 0;
    while length < name.len() && name[length] != 0 {
        length += 1;
    }
    String::from_utf16_lossy(&name[..length]) == value
}

pub struct PointerShape {
    pub data: Vec<u8>,
    pub info: DXGI_OUTDUPL_POINTER_SHAPE_INFO,
}

#[derive(Clone, Copy)]
pub struct PointerState {
    pub x: i32,
    pub y: i32,
    pub visible: bool,
}

pub struct CapturedFrame {
    pub texture: ID3D11Texture2D,
    pub width: u32,
    pub height: u32,
    pub format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
    pub rotation: DXGI_MODE_ROTATION,
    pub pointer: Option<PointerState>,
    pub shape: Option<std::sync::Arc<PointerShape>>,
}

pub struct Capturer {
    monitor_id: String,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    adapter: IDXGIAdapter1,
    output: IDXGIOutput1,
    output_desc: DXGI_OUTPUT_DESC,
    duplication: Option<IDXGIOutputDuplication>,
    rotation: DXGI_MODE_ROTATION,
    pointer: Option<PointerState>,
    shape: Option<std::sync::Arc<PointerShape>>,
}

impl Capturer {
    pub fn new(monitor_id: &str) -> Result<Self, CaptureError> {
        let (adapter, output, output_desc) =
            find_output(monitor_id).ok_or(CaptureError::MonitorLost)?;
        let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT;
        let levels = [
            D3D_FEATURE_LEVEL_11_0,
            D3D_FEATURE_LEVEL_10_1,
            D3D_FEATURE_LEVEL_10_0,
        ];
        let mut device = None;
        let mut context = None;
        let adapter_base: IDXGIAdapter = adapter
            .cast()
            .map_err(|error| failed("IDXGIAdapter", error))?;
        unsafe {
            D3D11CreateDevice(
                Some(&adapter_base),
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                flags,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .map_err(|error| failed("D3D11CreateDevice", error))?;
        }
        let device = device.ok_or_else(|| CaptureError::Failed("no D3D11 device".into()))?;
        let context = context.ok_or_else(|| CaptureError::Failed("no D3D11 context".into()))?;
        // The hardware MFT uses the same device from its own worker threads.
        // The immediate context is not thread-safe, so enable D3D10 multithread
        // protection before handing the device to Media Foundation. Without
        // this the capture thread and NVENC can race inside the driver and
        // deadlock in AcquireNextFrame/ReleaseFrame.
        match device.cast::<ID3D10Multithread>() {
            Ok(multithread) => unsafe {
                let _ = multithread.SetMultithreadProtected(true);
            },
            Err(error) => crate::logging::info(&format!(
                "D3D10 multithread protection unavailable: {error}"
            )),
        }
        let duplication = unsafe {
            output
                .DuplicateOutput(&device)
                .map_err(|error| failed("DuplicateOutput", error))?
        };
        let rotation = unsafe { duplication.GetDesc().Rotation };
        Ok(Self {
            monitor_id: monitor_id.to_string(),
            device,
            context,
            adapter,
            output,
            output_desc,
            duplication: Some(duplication),
            rotation,
            pointer: None,
            shape: None,
        })
    }

    pub fn device(&self) -> &ID3D11Device {
        &self.device
    }

    pub fn context(&self) -> &ID3D11DeviceContext {
        &self.context
    }

    pub fn grab(&mut self, timeout_ms: u32) -> Result<Option<CapturedFrame>, CaptureError> {
        if self.duplication.is_none() {
            self.recover_duplication()?;
        }
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource: Option<IDXGIResource> = None;
        let result = unsafe {
            self.duplication
                .as_ref()
                .expect("duplication")
                .AcquireNextFrame(timeout_ms, &mut info, &mut resource)
        };
        match result {
            Ok(()) => {}
            Err(error) if error.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(None),
            Err(error)
                if error.code() == DXGI_ERROR_ACCESS_LOST
                    || error.code() == DXGI_ERROR_INVALID_CALL =>
            {
                self.recover_duplication()?;
                return Ok(None);
            }
            Err(error) if error.code() == DXGI_ERROR_DEVICE_REMOVED => {
                return Err(CaptureError::DeviceLost)
            }
            Err(error) => return Err(failed("AcquireNextFrame", error)),
        }

        let resource = match resource {
            Some(resource) => resource,
            None => {
                self.release();
                return Ok(None);
            }
        };
        let texture: ID3D11Texture2D = match resource.cast() {
            Ok(texture) => texture,
            Err(error) => {
                self.release();
                return Err(failed("desktop resource", error));
            }
        };
        let mut desc = windows::Win32::Graphics::Direct3D11::D3D11_TEXTURE2D_DESC::default();
        unsafe { texture.GetDesc(&mut desc) };

        if info.PointerShapeBufferSize > 0 {
            let mut data = vec![0u8; info.PointerShapeBufferSize as usize];
            let mut shape_info = DXGI_OUTDUPL_POINTER_SHAPE_INFO::default();
            let mut required = 0u32;
            let shape_result = unsafe {
                self.duplication
                    .as_ref()
                    .expect("duplication")
                    .GetFramePointerShape(
                        data.len() as u32,
                        data.as_mut_ptr() as *mut _,
                        &mut required,
                        &mut shape_info,
                    )
            };
            if shape_result.is_ok() {
                self.shape = Some(std::sync::Arc::new(PointerShape {
                    data,
                    info: shape_info,
                }));
            }
        }

        if info.LastMouseUpdateTime != 0 {
            self.pointer = Some(PointerState {
                x: info.PointerPosition.Position.x,
                y: info.PointerPosition.Position.y,
                visible: info.PointerPosition.Visible.as_bool(),
            });
        }

        Ok(Some(CapturedFrame {
            texture,
            width: desc.Width,
            height: desc.Height,
            format: desc.Format,
            rotation: self.rotation,
            pointer: self.pointer,
            shape: self.shape.clone(),
        }))
    }

    pub fn release(&mut self) {
        if let Some(duplication) = self.duplication.as_ref() {
            let _ = unsafe { duplication.ReleaseFrame() };
        }
    }

    fn recover_duplication(&mut self) -> Result<(), CaptureError> {
        self.duplication = None;
        // Re-enumerate the output: the monitor may have been re-attached on the
        // same adapter. If its device name is gone, surface monitor_lost.
        let mut last_error = None;
        for attempt in 0..3 {
            if let Some((adapter, output, output_desc)) = find_output(&self.monitor_id) {
                self.adapter = adapter;
                self.output = output;
                self.output_desc = output_desc;
                match unsafe { self.output.DuplicateOutput(&self.device) } {
                    Ok(duplication) => {
                        self.rotation = unsafe { duplication.GetDesc().Rotation };
                        self.duplication = Some(duplication);
                        return Ok(());
                    }
                    Err(error) => last_error = Some(error),
                }
            } else {
                return Err(CaptureError::MonitorLost);
            }
            std::thread::sleep(std::time::Duration::from_millis(40 + attempt * 60));
        }
        Err(match last_error {
            Some(error) if error.code() == DXGI_ERROR_NOT_FOUND => CaptureError::MonitorLost,
            Some(error) => failed("DuplicateOutput recovery", error),
            None => CaptureError::Failed("desktop duplication recovery failed".into()),
        })
    }
}

fn find_output(monitor_id: &str) -> Option<(IDXGIAdapter1, IDXGIOutput1, DXGI_OUTPUT_DESC)> {
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1().ok()? };
    let mut index = 0;
    loop {
        let adapter = unsafe { factory.EnumAdapters1(index).ok()? };
        let mut output_index = 0;
        loop {
            let output = match unsafe { adapter.EnumOutputs(output_index) } {
                Ok(output) => output,
                Err(_) => break,
            };
            let output1: IDXGIOutput1 = match output.cast() {
                Ok(output1) => output1,
                Err(_) => {
                    output_index += 1;
                    continue;
                }
            };
            let desc = unsafe { output1.GetDesc().ok()? };
            if desc.AttachedToDesktop.as_bool() && wide_eq(&desc.DeviceName, monitor_id) {
                return Some((adapter, output1, desc));
            }
            output_index += 1;
        }
        index += 1;
    }
}

/// GPU converter for one desktop frame: BGRA (or HDR) -> NV12 720p, cursor
/// overlay, rotation and aspect fitting through ID3D11VideoProcessor.
pub struct FrameConverter {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    video_context: ID3D11VideoContext,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    source: ID3D11Texture2D,
    source_rtv: ID3D11RenderTargetView,
    input_view: ID3D11VideoProcessorInputView,
    outputs: Vec<(ID3D11Texture2D, ID3D11VideoProcessorOutputView)>,
    staging: Option<ID3D11Texture2D>,
    cursor: CursorRenderer,
    width: u32,
    height: u32,
    format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
    rotation: DXGI_MODE_ROTATION,
    pointer: Option<PointerState>,
}

impl FrameConverter {
    pub fn new(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        width: u32,
        height: u32,
        format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
        rotation: DXGI_MODE_ROTATION,
    ) -> Result<Self, CaptureError> {
        let video_device: ID3D11VideoDevice = device
            .cast()
            .map_err(|error| failed("ID3D11VideoDevice", error))?;
        let video_context: ID3D11VideoContext = context
            .cast()
            .map_err(|error| failed("ID3D11VideoContext", error))?;
        let (enumerator, processor) = create_processor(&video_device, width, height, rotation)?;
        configure_stream(&video_context, &processor, width, height, rotation);
        let (source, source_rtv, input_view) =
            create_source(device, &video_device, &enumerator, width, height, format)?;
        let outputs = create_outputs(device, &video_device, &enumerator)?;
        let cursor = CursorRenderer::new(device, context, width, height)?;
        Ok(Self {
            device: device.clone(),
            context: context.clone(),
            video_context,
            enumerator,
            processor,
            source,
            source_rtv,
            input_view,
            outputs,
            staging: None,
            cursor,
            width,
            height,
            format,
            rotation,
            pointer: None,
        })
    }

    pub fn matches(
        &self,
        width: u32,
        height: u32,
        format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
        rotation: DXGI_MODE_ROTATION,
    ) -> bool {
        self.width == width
            && self.height == height
            && self.format == format
            && self.rotation == rotation
    }

    /// Copies the captured desktop frame into the converter's private source
    /// texture and updates the cursor shape. The duplicated frame can be
    /// released immediately after this returns; the video processor never
    /// touches the duplication resource.
    pub fn prepare(&mut self, frame: &CapturedFrame) -> Result<(), CaptureError> {
        if let Some(shape) = frame.shape.as_ref() {
            self.cursor.update_shape(shape)?;
        }
        unsafe {
            self.context.CopyResource(&self.source, &frame.texture);
        }
        self.pointer = frame.pointer;
        Ok(())
    }

    /// Draws the cursor, converts the prepared frame to NV12 and returns the
    /// texture for the requested ring slot.
    pub fn convert(&mut self, slot: usize) -> Result<ID3D11Texture2D, CaptureError> {
        if let Some(pointer) = self.pointer {
            if pointer.visible {
                if let Some((x, y)) =
                    map_pointer(pointer.x, pointer.y, self.width, self.height, self.rotation)
                {
                    self.cursor.draw(&self.source_rtv, x, y)?;
                }
            }
        }
        let (output, view) = &self.outputs[slot % NV12_SLOTS];
        unsafe {
            let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: BOOL::from(true),
                OutputIndex: 0,
                InputFrameOrField: 0,
                pInputSurface: std::mem::ManuallyDrop::new(Some(self.input_view.clone())),
                ..Default::default()
            };
            let result = self.video_context.VideoProcessorBlt(
                &self.processor,
                view,
                0,
                std::slice::from_ref(&stream),
            );
            let _ = std::mem::ManuallyDrop::take(&mut stream.pInputSurface);
            result.map_err(|error| failed("VideoProcessorBlt", error))?;
        }
        let _ = &self.enumerator;
        let _ = &self.device;
        Ok(output.clone())
    }

    /// Reads an NV12 texture back into packed CPU memory for the software
    /// encoder fallback. The staging texture is allocated on first use and
    /// reused for every frame.
    pub fn read_nv12(&mut self, texture: &ID3D11Texture2D) -> Result<Vec<u8>, CaptureError> {
        if self.staging.is_none() {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: STREAM_WIDTH,
                Height: STREAM_HEIGHT,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_NV12,
                SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut staging = None;
            unsafe {
                self.device
                    .CreateTexture2D(&desc, None, Some(&mut staging))
                    .map_err(|error| failed("CreateTexture2D NV12 staging", error))?;
            }
            self.staging = Some(
                staging.ok_or_else(|| CaptureError::Failed("no NV12 staging texture".into()))?,
            );
        }
        let staging = self.staging.as_ref().expect("staging");
        unsafe {
            self.context.CopyResource(staging, texture);
        }
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        unsafe {
            self.context
                .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(|error| failed("Map NV12 staging", error))?;
        }
        let width = STREAM_WIDTH as usize;
        let height = STREAM_HEIGHT as usize;
        let mut packed = vec![0u8; width * height * 3 / 2];
        let source = mapped.pData as *const u8;
        if source.is_null() {
            unsafe { self.context.Unmap(staging, 0) };
            return Err(CaptureError::Failed(
                "Map NV12 staging returned a null pointer".into(),
            ));
        }
        let pitch = mapped.RowPitch as usize;
        unsafe {
            for row in 0..height {
                std::ptr::copy_nonoverlapping(
                    source.add(row * pitch),
                    packed.as_mut_ptr().add(row * width),
                    width,
                );
            }
            let uv_plane = source.add(pitch * height);
            let uv_offset = width * height;
            for row in 0..height / 2 {
                std::ptr::copy_nonoverlapping(
                    uv_plane.add(row * pitch),
                    packed.as_mut_ptr().add(uv_offset + row * width),
                    width,
                );
            }
            self.context.Unmap(staging, 0);
        }
        Ok(packed)
    }
}

fn create_processor(
    video_device: &ID3D11VideoDevice,
    width: u32,
    height: u32,
    rotation: DXGI_MODE_ROTATION,
) -> Result<(ID3D11VideoProcessorEnumerator, ID3D11VideoProcessor), CaptureError> {
    let _ = rotation;
    let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
        InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
        InputFrameRate: DXGI_RATIONAL {
            Numerator: 30,
            Denominator: 1,
        },
        InputWidth: width,
        InputHeight: height,
        OutputFrameRate: DXGI_RATIONAL {
            Numerator: 30,
            Denominator: 1,
        },
        OutputWidth: STREAM_WIDTH,
        OutputHeight: STREAM_HEIGHT,
        Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
    };
    let enumerator = unsafe {
        video_device
            .CreateVideoProcessorEnumerator(&content)
            .map_err(|error| failed("CreateVideoProcessorEnumerator", error))?
    };
    let processor = unsafe {
        video_device
            .CreateVideoProcessor(&enumerator, 0)
            .map_err(|error| failed("CreateVideoProcessor", error))?
    };
    Ok((enumerator, processor))
}

fn configure_stream(
    video_context: &ID3D11VideoContext,
    processor: &ID3D11VideoProcessor,
    width: u32,
    height: u32,
    rotation: DXGI_MODE_ROTATION,
) {
    let display_width = if rotation_is_vertical(rotation) {
        height
    } else {
        width
    };
    let display_height = if rotation_is_vertical(rotation) {
        width
    } else {
        height
    };
    let scale = f64::min(
        STREAM_WIDTH as f64 / display_width.max(1) as f64,
        STREAM_HEIGHT as f64 / display_height.max(1) as f64,
    );
    let dest_width = (((display_width as f64 * scale) as i32).max(2)) & !1;
    let dest_height = (((display_height as f64 * scale) as i32).max(2)) & !1;
    let source = RECT {
        left: 0,
        top: 0,
        right: width as i32,
        bottom: height as i32,
    };
    let dest = RECT {
        left: (STREAM_WIDTH as i32 - dest_width) / 2,
        top: (STREAM_HEIGHT as i32 - dest_height) / 2,
        right: (STREAM_WIDTH as i32 + dest_width) / 2,
        bottom: (STREAM_HEIGHT as i32 + dest_height) / 2,
    };
    let vp_rotation = match rotation {
        DXGI_MODE_ROTATION_ROTATE90 => D3D11_VIDEO_PROCESSOR_ROTATION_90,
        DXGI_MODE_ROTATION_ROTATE180 => D3D11_VIDEO_PROCESSOR_ROTATION_180,
        DXGI_MODE_ROTATION_ROTATE270 => D3D11_VIDEO_PROCESSOR_ROTATION_270,
        _ => D3D11_VIDEO_PROCESSOR_ROTATION_IDENTITY,
    };
    unsafe {
        video_context.VideoProcessorSetStreamFrameFormat(
            processor,
            0,
            D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
        );
        video_context.VideoProcessorSetStreamSourceRect(processor, 0, true, Some(&source));
        video_context.VideoProcessorSetStreamDestRect(
            processor,
            0,
            rotation != DXGI_MODE_ROTATION_IDENTITY,
            Some(&dest),
        );
        video_context.VideoProcessorSetStreamRotation(
            processor,
            0,
            vp_rotation != D3D11_VIDEO_PROCESSOR_ROTATION_IDENTITY,
            vp_rotation,
        );
    }
}

fn rotation_is_vertical(rotation: DXGI_MODE_ROTATION) -> bool {
    rotation == DXGI_MODE_ROTATION_ROTATE90 || rotation == DXGI_MODE_ROTATION_ROTATE270
}

fn create_source(
    device: &ID3D11Device,
    video_device: &ID3D11VideoDevice,
    enumerator: &ID3D11VideoProcessorEnumerator,
    width: u32,
    height: u32,
    format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
) -> Result<
    (
        ID3D11Texture2D,
        ID3D11RenderTargetView,
        ID3D11VideoProcessorInputView,
    ),
    CaptureError,
> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut texture = None;
    unsafe {
        device
            .CreateTexture2D(&desc, None, Some(&mut texture))
            .map_err(|error| failed("CreateTexture2D source", error))?;
    }
    let texture = texture.ok_or_else(|| CaptureError::Failed("no source texture".into()))?;
    let mut rtv = None;
    unsafe {
        device
            .CreateRenderTargetView(&texture, None, Some(&mut rtv))
            .map_err(|error| failed("CreateRenderTargetView", error))?;
    }
    let rtv = rtv.ok_or_else(|| CaptureError::Failed("no source view".into()))?;
    let view_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
        FourCC: 0,
        ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
        Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
            Texture2D: windows::Win32::Graphics::Direct3D11::D3D11_TEX2D_VPIV {
                MipSlice: 0,
                ArraySlice: 0,
            },
        },
    };
    let mut view = None;
    unsafe {
        video_device
            .CreateVideoProcessorInputView(&texture, enumerator, &view_desc, Some(&mut view))
            .map_err(|error| failed("CreateVideoProcessorInputView", error))?;
    }
    let view = view.ok_or_else(|| CaptureError::Failed("no input view".into()))?;
    Ok((texture, rtv, view))
}

fn create_outputs(
    device: &ID3D11Device,
    video_device: &ID3D11VideoDevice,
    enumerator: &ID3D11VideoProcessorEnumerator,
) -> Result<Vec<(ID3D11Texture2D, ID3D11VideoProcessorOutputView)>, CaptureError> {
    let mut outputs = Vec::with_capacity(NV12_SLOTS);
    for _ in 0..NV12_SLOTS {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: STREAM_WIDTH,
            Height: STREAM_HEIGHT,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_NV12,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: (D3D11_RESOURCE_MISC_SHARED.0) as u32,
        };
        let mut texture = None;
        unsafe {
            device
                .CreateTexture2D(&desc, None, Some(&mut texture))
                .map_err(|error| failed("CreateTexture2D NV12", error))?;
        }
        let texture = texture.ok_or_else(|| CaptureError::Failed("no NV12 texture".into()))?;
        let view_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                Texture2D: windows::Win32::Graphics::Direct3D11::D3D11_TEX2D_VPOV { MipSlice: 0 },
            },
        };
        let mut view = None;
        unsafe {
            video_device
                .CreateVideoProcessorOutputView(&texture, enumerator, &view_desc, Some(&mut view))
                .map_err(|error| failed("CreateVideoProcessorOutputView", error))?;
        }
        let view = view.ok_or_else(|| CaptureError::Failed("no output view".into()))?;
        outputs.push((texture, view));
    }
    Ok(outputs)
}

fn map_pointer(
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    rotation: DXGI_MODE_ROTATION,
) -> Option<(i32, i32)> {
    let w = width as i32;
    let h = height as i32;
    let mapped = match rotation {
        DXGI_MODE_ROTATION_ROTATE90 => (y, h - x),
        DXGI_MODE_ROTATION_ROTATE180 => (w - x, h - y),
        DXGI_MODE_ROTATION_ROTATE270 => (w - y, x),
        _ => (x, y),
    };
    if mapped.0 < -512 || mapped.1 < -512 || mapped.0 > w + 512 || mapped.1 > h + 512 {
        None
    } else {
        Some(mapped)
    }
}

const CURSOR_SHADER: &[u8] = br#"
struct VSIn { float2 pos : POSITION; float2 uv : TEXCOORD0; };
struct VSOut { float4 pos : SV_POSITION; float2 uv : TEXCOORD0; };
VSOut vs_main(VSIn input) {
    VSOut output;
    output.pos = float4(input.pos, 0.0f, 1.0f);
    output.uv = input.uv;
    return output;
}
Texture2D cursor_tex : register(t0);
SamplerState cursor_sampler : register(s0);
float4 ps_main(VSOut input) : SV_TARGET {
    return cursor_tex.Sample(cursor_sampler, input.uv);
}
"#;

type D3DCompileFn = unsafe extern "system" fn(
    *const core::ffi::c_void,
    usize,
    PCSTR,
    *const core::ffi::c_void,
    *mut core::ffi::c_void,
    PCSTR,
    PCSTR,
    u32,
    u32,
    *mut Option<ID3DBlob>,
    *mut Option<ID3DBlob>,
) -> windows::core::HRESULT;

/// d3dcompiler_47.dll is loaded on demand. The blob's vtable lives in that
/// DLL, so copy the bytecode out before releasing the module.
unsafe fn compile_cursor_shader(
    entry_point: &[u8],
    profile: &[u8],
) -> Result<Vec<u8>, CaptureError> {
    const D3DCOMPILE_ENABLE_STRICTNESS: u32 = 2048;
    let name = windows::core::HSTRING::from("d3dcompiler_47.dll");
    let module = LoadLibraryW(&name).map_err(|error| failed("LoadLibrary d3dcompiler", error))?;
    let Some(proc) = GetProcAddress(module, PCSTR::from_raw(c"D3DCompile".as_ptr().cast())) else {
        let _ = FreeLibrary(module);
        return Err(CaptureError::Failed(
            "D3DCompile was not found in d3dcompiler_47.dll".into(),
        ));
    };
    let compile: D3DCompileFn = std::mem::transmute(proc);
    let mut blob: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    let result = compile(
        CURSOR_SHADER.as_ptr() as *const _,
        CURSOR_SHADER.len(),
        PCSTR::from_raw(c"cursor.hlsl".as_ptr().cast()),
        std::ptr::null(),
        std::ptr::null_mut(),
        PCSTR::from_raw(entry_point.as_ptr()),
        PCSTR::from_raw(profile.as_ptr()),
        D3DCOMPILE_ENABLE_STRICTNESS,
        0,
        &mut blob,
        &mut errors,
    )
    .ok();
    if let Err(error) = result {
        drop(blob);
        drop(errors);
        let _ = FreeLibrary(module);
        return Err(failed("D3DCompile cursor shader", error));
    }
    let Some(blob) = blob else {
        drop(errors);
        let _ = FreeLibrary(module);
        return Err(CaptureError::Failed("no cursor shader blob".into()));
    };
    let pointer = blob.GetBufferPointer() as *const u8;
    let length = blob.GetBufferSize();
    let bytes = if pointer.is_null() || length == 0 {
        Vec::new()
    } else {
        std::slice::from_raw_parts(pointer, length).to_vec()
    };
    drop(blob);
    drop(errors);
    let _ = FreeLibrary(module);
    if bytes.is_empty() {
        return Err(CaptureError::Failed("empty cursor shader blob".into()));
    }
    Ok(bytes)
}

struct CursorRenderer {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    vertex_shader: ID3D11VertexShader,
    pixel_shader: ID3D11PixelShader,
    input_layout: ID3D11InputLayout,
    sampler: ID3D11SamplerState,
    blend_state: windows::Win32::Graphics::Direct3D11::ID3D11BlendState,
    raster_state: windows::Win32::Graphics::Direct3D11::ID3D11RasterizerState,
    vertices: ID3D11Buffer,
    width: u32,
    height: u32,
    texture: Option<ID3D11Texture2D>,
    view: Option<ID3D11ShaderResourceView>,
    cursor_width: u32,
    cursor_height: u32,
    hotspot_x: i32,
    hotspot_y: i32,
    shape_key: Option<(u32, u32, u32, Vec<u8>)>,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CursorVertex {
    x: f32,
    y: f32,
    u: f32,
    v: f32,
}

impl CursorRenderer {
    fn new(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        width: u32,
        height: u32,
    ) -> Result<Self, CaptureError> {
        unsafe {
            let vs_bytes = compile_cursor_shader(b"vs_main\0", b"vs_4_0\0")?;
            let ps_bytes = compile_cursor_shader(b"ps_main\0", b"ps_4_0\0")?;
            let mut vertex_shader = None;
            device
                .CreateVertexShader(&vs_bytes, None, Some(&mut vertex_shader))
                .map_err(|error| failed("CreateVertexShader", error))?;
            let vertex_shader =
                vertex_shader.ok_or_else(|| CaptureError::Failed("no vertex shader".into()))?;
            let mut pixel_shader = None;
            device
                .CreatePixelShader(&ps_bytes, None, Some(&mut pixel_shader))
                .map_err(|error| failed("CreatePixelShader", error))?;
            let pixel_shader =
                pixel_shader.ok_or_else(|| CaptureError::Failed("no pixel shader".into()))?;
            let elements = [
                D3D11_INPUT_ELEMENT_DESC {
                    SemanticName: PCSTR::from_raw(c"POSITION".as_ptr().cast()),
                    SemanticIndex: 0,
                    Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32G32_FLOAT,
                    InputSlot: 0,
                    AlignedByteOffset: 0,
                    InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
                    InstanceDataStepRate: 0,
                },
                D3D11_INPUT_ELEMENT_DESC {
                    SemanticName: PCSTR::from_raw(c"TEXCOORD".as_ptr().cast()),
                    SemanticIndex: 0,
                    Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32G32_FLOAT,
                    InputSlot: 0,
                    AlignedByteOffset: 8,
                    InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
                    InstanceDataStepRate: 0,
                },
            ];
            let mut input_layout = None;
            device
                .CreateInputLayout(&elements, &vs_bytes, Some(&mut input_layout))
                .map_err(|error| failed("CreateInputLayout", error))?;
            let input_layout =
                input_layout.ok_or_else(|| CaptureError::Failed("no input layout".into()))?;

            let sampler_desc = D3D11_SAMPLER_DESC {
                Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                ComparisonFunc: D3D11_COMPARISON_NEVER,
                ..Default::default()
            };
            let mut sampler = None;
            device
                .CreateSamplerState(&sampler_desc, Some(&mut sampler))
                .map_err(|error| failed("CreateSamplerState", error))?;
            let sampler = sampler.ok_or_else(|| CaptureError::Failed("no sampler".into()))?;

            let mut blend = D3D11_BLEND_DESC::default();
            blend.RenderTarget[0].BlendEnable = BOOL::from(true);
            blend.RenderTarget[0].SrcBlend = D3D11_BLEND_SRC_ALPHA;
            blend.RenderTarget[0].DestBlend = D3D11_BLEND_INV_SRC_ALPHA;
            blend.RenderTarget[0].BlendOp = D3D11_BLEND_OP_ADD;
            blend.RenderTarget[0].SrcBlendAlpha = D3D11_BLEND_ONE;
            blend.RenderTarget[0].DestBlendAlpha = D3D11_BLEND_INV_SRC_ALPHA;
            blend.RenderTarget[0].BlendOpAlpha = D3D11_BLEND_OP_ADD;
            blend.RenderTarget[0].RenderTargetWriteMask = 0x0f;
            let mut blend_state = None;
            device
                .CreateBlendState(&blend, Some(&mut blend_state))
                .map_err(|error| failed("CreateBlendState", error))?;
            let blend_state =
                blend_state.ok_or_else(|| CaptureError::Failed("no blend state".into()))?;
            let raster = D3D11_RASTERIZER_DESC {
                FillMode: D3D11_FILL_SOLID,
                CullMode: D3D11_CULL_NONE,
                DepthClipEnable: BOOL::from(false),
                ..Default::default()
            };
            let mut raster_state = None;
            device
                .CreateRasterizerState(&raster, Some(&mut raster_state))
                .map_err(|error| failed("CreateRasterizerState", error))?;
            let raster_state =
                raster_state.ok_or_else(|| CaptureError::Failed("no rasterizer".into()))?;

            let buffer_desc = windows::Win32::Graphics::Direct3D11::D3D11_BUFFER_DESC {
                ByteWidth: (std::mem::size_of::<CursorVertex>() * 4) as u32,
                Usage: D3D11_USAGE_DYNAMIC,
                BindFlags: D3D11_BIND_VERTEX_BUFFER.0 as u32,
                CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                MiscFlags: 0,
                StructureByteStride: 0,
            };
            let mut vertices = None;
            device
                .CreateBuffer(&buffer_desc, None, Some(&mut vertices))
                .map_err(|error| failed("CreateBuffer", error))?;
            let vertices =
                vertices.ok_or_else(|| CaptureError::Failed("no vertex buffer".into()))?;

            context.OMSetBlendState(&blend_state, None, u32::MAX);
            context.RSSetState(&raster_state);
            Ok(Self {
                device: device.clone(),
                context: context.clone(),
                vertex_shader,
                pixel_shader,
                input_layout,
                sampler,
                blend_state,
                raster_state,
                vertices,
                width,
                height,
                texture: None,
                view: None,
                cursor_width: 0,
                cursor_height: 0,
                hotspot_x: 0,
                hotspot_y: 0,
                shape_key: None,
            })
        }
    }

    fn update_shape(&mut self, shape: &PointerShape) -> Result<(), CaptureError> {
        let shape_type = shape.info.Type;
        let mut key = vec![shape_type as u8];
        key.extend_from_slice(&shape.info.Width.to_le_bytes());
        key.extend_from_slice(&shape.info.Height.to_le_bytes());
        key.extend_from_slice(&shape.data);
        if self.shape_key.as_ref().is_some_and(|existing| {
            existing.0 == shape.info.Width
                && existing.1 == shape.info.Height
                && existing.2 == shape_type
                && existing.3 == key
        }) {
            return Ok(());
        }

        let (pixels, width, height) = build_cursor_pixels(shape)?;
        if width == 0 || height == 0 {
            self.texture = None;
            self.view = None;
            self.cursor_width = 0;
            self.cursor_height = 0;
            return Ok(());
        }
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DYNAMIC,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
            MiscFlags: 0,
        };
        let mut texture = None;
        unsafe {
            self.device
                .CreateTexture2D(&desc, None, Some(&mut texture))
                .map_err(|error| failed("cursor CreateTexture2D", error))?;
        }
        let texture = texture.ok_or_else(|| CaptureError::Failed("no cursor texture".into()))?;
        unsafe {
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(&texture, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))
                .map_err(|error| failed("cursor Map", error))?;
            let dst = mapped.pData as *mut u8;
            let pitch = mapped.RowPitch as usize;
            for row in 0..height as usize {
                std::ptr::copy_nonoverlapping(
                    pixels.as_ptr().add(row * width as usize * 4),
                    dst.add(row * pitch),
                    width as usize * 4,
                );
            }
            self.context.Unmap(&texture, 0);
        }
        let mut view = None;
        unsafe {
            self.device
                .CreateShaderResourceView(&texture, None, Some(&mut view))
                .map_err(|error| failed("cursor SRV", error))?;
        }
        self.texture = Some(texture);
        self.view = view;
        self.cursor_width = width;
        self.cursor_height = height;
        self.hotspot_x = shape.info.HotSpot.x;
        self.hotspot_y = shape.info.HotSpot.y;
        self.shape_key = Some((shape.info.Width, shape.info.Height, shape_type, key));
        Ok(())
    }

    fn draw(
        &mut self,
        target: &ID3D11RenderTargetView,
        x: i32,
        y: i32,
    ) -> Result<(), CaptureError> {
        let Some(view) = self.view.as_ref() else {
            return Ok(());
        };
        let left = x - self.hotspot_x;
        let top = y - self.hotspot_y;
        let right = left + self.cursor_width as i32;
        let bottom = top + self.cursor_height as i32;
        let w = self.width as f32;
        let h = self.height as f32;
        let to_ndc_x = |value: i32| (value as f32 / w) * 2.0 - 1.0;
        let to_ndc_y = |value: i32| 1.0 - (value as f32 / h) * 2.0;
        let vertices = [
            CursorVertex {
                x: to_ndc_x(left),
                y: to_ndc_y(top),
                u: 0.0,
                v: 0.0,
            },
            CursorVertex {
                x: to_ndc_x(right),
                y: to_ndc_y(top),
                u: 1.0,
                v: 0.0,
            },
            CursorVertex {
                x: to_ndc_x(left),
                y: to_ndc_y(bottom),
                u: 0.0,
                v: 1.0,
            },
            CursorVertex {
                x: to_ndc_x(right),
                y: to_ndc_y(bottom),
                u: 1.0,
                v: 1.0,
            },
        ];
        unsafe {
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(
                    &self.vertices,
                    0,
                    D3D11_MAP_WRITE_DISCARD,
                    0,
                    Some(&mut mapped),
                )
                .map_err(|error| failed("cursor vertex Map", error))?;
            std::ptr::copy_nonoverlapping(vertices.as_ptr(), mapped.pData as *mut CursorVertex, 4);
            self.context.Unmap(&self.vertices, 0);

            let viewport = D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: self.width as f32,
                Height: self.height as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            };
            self.context.RSSetViewports(Some(&[viewport]));
            self.context
                .OMSetRenderTargets(Some(&[Some(target.clone())]), None);
            self.context
                .OMSetBlendState(&self.blend_state, None, u32::MAX);
            self.context.RSSetState(&self.raster_state);
            self.context.IASetInputLayout(&self.input_layout);
            self.context.VSSetShader(&self.vertex_shader, None);
            self.context.PSSetShader(&self.pixel_shader, None);
            self.context
                .PSSetShaderResources(0, Some(&[Some(view.clone())]));
            self.context
                .PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
            let stride = std::mem::size_of::<CursorVertex>() as u32;
            let offset = 0u32;
            let buffer = Some(self.vertices.clone());
            self.context
                .IASetVertexBuffers(0, 1, Some(&buffer), Some(&stride), Some(&offset));
            self.context.IASetPrimitiveTopology(
                windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP,
            );
            self.context.Draw(4, 0);
        }
        Ok(())
    }
}

fn build_cursor_pixels(shape: &PointerShape) -> Result<(Vec<u8>, u32, u32), CaptureError> {
    let info = &shape.info;
    let shape_type = info.Type;
    let width = info.Width;
    let mut height = info.Height;
    let pitch = info.Pitch as usize;
    if shape_type == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME.0 as u32 {
        height /= 2;
    }
    if width == 0 || height == 0 {
        return Ok((Vec::new(), 0, 0));
    }
    let mut pixels = vec![0u8; width as usize * height as usize * 4];
    match shape_type {
        value
            if value == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR.0 as u32
                || value == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR.0 as u32 =>
        {
            let mut any_alpha = false;
            for row in 0..height as usize {
                let src_row = row * pitch;
                if src_row >= shape.data.len() {
                    break;
                }
                let copy = (width as usize * 4).min(shape.data.len() - src_row);
                pixels[row * width as usize * 4..row * width as usize * 4 + copy]
                    .copy_from_slice(&shape.data[src_row..src_row + copy]);
                for column in 0..width as usize {
                    if pixels[(row * width as usize + column) * 4 + 3] != 0 {
                        any_alpha = true;
                        break;
                    }
                }
            }
            if !any_alpha {
                for pixel in pixels.chunks_exact_mut(4) {
                    if pixel[0] | pixel[1] | pixel[2] != 0 {
                        pixel[3] = 255;
                    }
                }
            }
        }
        _ => {
            // Monochrome: AND mask followed by XOR mask, 1 bit per pixel.
            let mask_row = (width as usize).div_ceil(8);
            for row in 0..height as usize {
                let and_row = row * pitch.max(mask_row);
                let xor_row = and_row + height as usize * pitch.max(mask_row);
                for column in 0..width as usize {
                    let and_bit = shape
                        .data
                        .get(and_row + column / 8)
                        .map(|byte| byte & (0x80 >> (column % 8)) != 0)
                        .unwrap_or(false);
                    let xor_bit = shape
                        .data
                        .get(xor_row + column / 8)
                        .map(|byte| byte & (0x80 >> (column % 8)) != 0)
                        .unwrap_or(false);
                    let index = (row * width as usize + column) * 4;
                    if and_bit && !xor_bit {
                        pixels[index + 3] = 0;
                    } else {
                        let value = if xor_bit { 255 } else { 0 };
                        pixels[index] = value;
                        pixels[index + 1] = value;
                        pixels[index + 2] = value;
                        pixels[index + 3] = 255;
                    }
                }
            }
        }
    }
    Ok((pixels, width, height))
}
