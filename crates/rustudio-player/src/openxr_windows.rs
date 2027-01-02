//! Windows OpenXR stereo presentation through a private WGL context.
//! The renderer supplies top-down RGBA pixels for each runtime view.
use openxr as xr;
use std::{ffi::c_void, ptr};
type Handle = *mut c_void;
#[repr(C)]
struct PixelFormat {
    size: u16, version: u16, flags: u32, pixel_type: u8, color_bits: u8,
    red_bits: u8, red_shift: u8, green_bits: u8, green_shift: u8,
    blue_bits: u8, blue_shift: u8, alpha_bits: u8, alpha_shift: u8,
    accum_bits: u8, accum_red: u8, accum_green: u8, accum_blue: u8,
    accum_alpha: u8, depth_bits: u8, stencil_bits: u8, aux_buffers: u8,
    layer_type: u8, reserved: u8, layer_mask: u32, visible_mask: u32, damage_mask: u32,
}
#[link(name="user32")]
unsafe extern "system" {
    fn CreateWindowExW(ex: u32, class: *const u16, title: *const u16, style: u32,
        x: i32, y: i32, w: i32, h: i32, parent: Handle, menu: Handle, instance: Handle, param: Handle) -> Handle;
    fn DestroyWindow(w: Handle) -> i32;
    fn GetDC(w: Handle) -> Handle;
    fn ReleaseDC(w: Handle, dc: Handle) -> i32;
}
#[link(name="gdi32")]
unsafe extern "system" {
    fn ChoosePixelFormat(dc: Handle, p: *const PixelFormat) -> i32;
    fn SetPixelFormat(dc: Handle, n: i32, p: *const PixelFormat) -> i32;
}
#[link(name="opengl32")]
unsafe extern "system" {
    fn wglCreateContext(dc: Handle) -> Handle;
    fn wglMakeCurrent(dc: Handle, rc: Handle) -> i32;
    fn wglDeleteContext(rc: Handle) -> i32;
    fn wglGetCurrentContext() -> Handle;
    fn wglGetCurrentDC() -> Handle;
    fn glBindTexture(target: u32, texture: u32);
    fn glGenTextures(n: i32, textures: *mut u32);
    fn glDeleteTextures(n: i32, textures: *const u32);
    fn glTexParameteri(target: u32, name: u32, value: i32);
    fn glTexImage2D(target: u32, level: i32, internal: i32, w: i32, h: i32,
        border: i32, format: u32, ty: u32, data: *const c_void);
    fn wglGetProcAddress(name: *const u8) -> *const c_void;
    fn glPixelStorei(name: u32, value: i32);
    fn glTexSubImage2D(target: u32, level: i32, x: i32, y: i32, w: i32, h: i32,
        format: u32, ty: u32, data: *const c_void);
    fn glFlush();
    fn glGetError() -> u32;
}
struct Wgl { window: Handle, dc: Handle, rc: Handle }
impl Wgl {
    fn new() -> Result<Self, String> {
        unsafe {
            let class: Vec<u16> = "STATIC".encode_utf16().chain(Some(0)).collect();
            let window = CreateWindowExW(0, class.as_ptr(), class.as_ptr(), 0x80000000,
                0, 0, 1, 1, ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
            if window.is_null() { return Err("Cannot create OpenXR window".into()); }
            let mut gl = Self { window, dc: GetDC(window), rc: ptr::null_mut() };
            if gl.dc.is_null() { return Err("Cannot acquire OpenXR device context".into()); }
            let p = PixelFormat { size: std::mem::size_of::<PixelFormat>() as u16,
                version: 1, flags: 0x00000004 | 0x00000020, color_bits: 32,
                alpha_bits: 8, ..std::mem::zeroed() };
            let format = ChoosePixelFormat(gl.dc, &p);
            if format == 0 || SetPixelFormat(gl.dc, format, &p) == 0 {
                return Err("Cannot set OpenXR pixel format".into());
            }
            gl.rc = wglCreateContext(gl.dc);
            if gl.rc.is_null() {
                return Err("Cannot create OpenXR OpenGL context".into());
            }
            Ok(gl)
        }
    }
}
impl Drop for Wgl {
    fn drop(&mut self) { unsafe {
        if !self.rc.is_null() { wglDeleteContext(self.rc); }
        if !self.dc.is_null() { ReleaseDC(self.window, self.dc); }
        if !self.window.is_null() { DestroyWindow(self.window); }
    } }
}
struct Current { dc: Handle, rc: Handle }
impl Current {
    fn bind(gl: &Wgl) -> Result<Self, String> {
        unsafe {
            let previous = Self { dc: wglGetCurrentDC(), rc: wglGetCurrentContext() };
            if wglMakeCurrent(gl.dc, gl.rc) == 0 { return Err("Cannot activate OpenXR context".into()); }
            Ok(previous)
        }
    }
}
impl Drop for Current {
    fn drop(&mut self) { unsafe { wglMakeCurrent(self.dc, self.rc); } }
}
// Upload mapped wgpu rows without a CPU copy or per-pixel conversion. A GL
// framebuffer blit handles the vertical inversion required by OpenXR.
struct GlUpload {
    texture: u32,
    fbos: [u32; 2],
    size: [u32; 2],
    bind: unsafe extern "system" fn(u32, u32),
    attach: unsafe extern "system" fn(u32, u32, u32, u32, i32),
    status: unsafe extern "system" fn(u32) -> u32,
    blit: unsafe extern "system" fn(i32, i32, i32, i32, i32, i32, i32, i32, u32, u32),
    delete: unsafe extern "system" fn(i32, *const u32),
}
impl GlUpload {
    fn new() -> Option<Self> {
        unsafe {
            let proc = |name: &[u8]| {
                let p = wglGetProcAddress(name.as_ptr());
                if (p as usize) <= 3 || p as usize == usize::MAX { None } else { Some(p) }
            };
            let gen: unsafe extern "system" fn(i32, *mut u32) = std::mem::transmute(proc(b"glGenFramebuffers\0")?);
            let bind = std::mem::transmute::<*const c_void, unsafe extern "system" fn(u32, u32)>(proc(b"glBindFramebuffer\0")?);
            let attach = std::mem::transmute::<*const c_void, unsafe extern "system" fn(u32, u32, u32, u32, i32)>(proc(b"glFramebufferTexture2D\0")?);
            let status = std::mem::transmute::<*const c_void, unsafe extern "system" fn(u32) -> u32>(proc(b"glCheckFramebufferStatus\0")?);
            let blit = std::mem::transmute::<*const c_void, unsafe extern "system" fn(i32, i32, i32, i32, i32, i32, i32, i32, u32, u32)>(proc(b"glBlitFramebuffer\0")?);
            let delete = std::mem::transmute::<*const c_void, unsafe extern "system" fn(i32, *const u32)>(proc(b"glDeleteFramebuffers\0")?);
            let mut texture = 0;
            let mut fbos = [0; 2];
            glGenTextures(1, &mut texture);
            gen(2, fbos.as_mut_ptr());
            Some(Self { texture, fbos, size: [0; 2], bind, attach, status, blit, delete })
        }
    }
    fn upload(&mut self, data: &[u8], row: u32, bgra: bool, size: [u32; 2], destination: u32) -> bool {
        const TEX: u32 = 0x0de1;
        const READ: u32 = 0x8ca8;
        const DRAW: u32 = 0x8ca9;
        const COLOR: u32 = 0x8ce0;
        unsafe {
            let [w, h] = size;
            glBindTexture(TEX, self.texture);
            if self.size != size {
                glTexParameteri(TEX, 0x2801, 0x2600);
                glTexParameteri(TEX, 0x2800, 0x2600);
                glTexImage2D(TEX, 0, 0x8058, w as i32, h as i32, 0, 0x1908, 0x1401, ptr::null());
                self.size = size;
            }
            glPixelStorei(0x0cf2, (row / 4) as i32);
            glTexSubImage2D(TEX, 0, 0, 0, w as i32, h as i32,
                if bgra { 0x80e1 } else { 0x1908 }, 0x1401, data.as_ptr().cast());
            glPixelStorei(0x0cf2, 0);
            (self.bind)(READ, self.fbos[0]);
            (self.attach)(READ, COLOR, TEX, self.texture, 0);
            (self.bind)(DRAW, self.fbos[1]);
            (self.attach)(DRAW, COLOR, TEX, destination, 0);
            let ok = (self.status)(READ) == 0x8cd5 && (self.status)(DRAW) == 0x8cd5;
            if ok {
                (self.blit)(0, 0, w as i32, h as i32, 0, h as i32, w as i32, 0, 0x4000, 0x2600);
            }
            (self.bind)(READ, 0);
            (self.bind)(DRAW, 0);
            glFlush();
            ok && glGetError() == 0
        }
    }
    // Called with the session's GL context current.
    fn destroy(self) {
        unsafe { (self.delete)(2, self.fbos.as_ptr()); glDeleteTextures(1, &self.texture); }
    }
}

fn upload_fallback(data: &[u8], row: u32, bgra: bool, size: [u32; 2], destination: u32) {
    let [w, h] = size;
    let mut pixels = Vec::with_capacity(w as usize * h as usize * 4);
    for line in data.chunks_exact(row as usize).rev() {
        pixels.extend_from_slice(&line[..w as usize * 4]);
    }
    unsafe {
        glBindTexture(0x0de1, destination);
        glTexSubImage2D(0x0de1, 0, 0, 0, w as i32, h as i32,
            if bgra { 0x80e1 } else { 0x1908 }, 0x1401, pixels.as_ptr().cast());
        glFlush();
    }
}

struct Eye { chain: xr::Swapchain<xr::OpenGL>, images: Vec<u32>, size: [u32; 2] }
struct XrHandles {
    instance: xr::Instance,
    session: xr::Session<xr::OpenGL>,
    waiter: xr::FrameWaiter,
    stream: xr::FrameStream<xr::OpenGL>,
    space: xr::Space,
    actions: xr::ActionSet,
    grip: xr::Action<xr::Posef>,
    aim: xr::Action<xr::Posef>,
    buttons: [xr::Action<bool>; 5],
    stick: xr::Action<xr::Vector2f>,
    hands: [xr::Space; 2],
    aims: [xr::Space; 2],
    hand_paths: [xr::Path; 2],
    eyes: Vec<Eye>,
}
pub struct VrSession {
    handles: Option<XrHandles>,
    blend: xr::EnvironmentBlendMode,
    running: bool,
    upload: Option<Option<GlUpload>>,
    state: xr::SessionState,
    // Keep the graphics binding alive until all session resources are destroyed.
    _gl: Wgl,
}
impl VrSession {
    pub fn new() -> Result<Self, String> {
        let map = |e: xr::sys::Result| format!("OpenXR: {e:?}");
        let entry = xr::Entry::linked(&()).map_err(|e| e.to_string())?;
        let available = entry.enumerate_extensions().map_err(map)?;
        if !available.khr_opengl_enable { return Err("OpenXR runtime lacks XR_KHR_opengl_enable".into()); }
        let mut extensions = xr::ExtensionSet::default();
        extensions.khr_opengl_enable = true;
        let instance = entry.create_instance(&xr::ApplicationInfo {
            application_name: "rustudio", ..Default::default()
        }, &extensions, &[], &()).map_err(map)?;
        let system = instance.system(xr::FormFactor::HEAD_MOUNTED_DISPLAY).map_err(map)?;
        let device_name = instance.system_properties(system).map(|p| p.system_name)
            .unwrap_or_else(|_| "OpenXR".to_owned());
        let _requirements = instance.graphics_requirements::<xr::OpenGL>(system).map_err(map)?;
        let gl = Wgl::new()?;
        let _current = Current::bind(&gl)?;
        // The GL context stays current on this thread for the session lifetime.
        let (session, waiter, stream) = unsafe {
            instance.create_session::<xr::OpenGL>(system, &xr::opengl::SessionCreateInfo::Windows {
                h_dc: gl.dc as isize, h_glrc: gl.rc as isize,
            })
        }.map_err(map)?;
        let hand_paths = [
            instance.string_to_path("/user/hand/left").map_err(map)?,
            instance.string_to_path("/user/hand/right").map_err(map)?,
        ];
        let actions = instance.create_action_set("tracking", "Tracking", 0).map_err(map)?;
        let grip = actions.create_action::<xr::Posef>("grip", "Hand pose", &hand_paths).map_err(map)?;
        let aim = actions.create_action::<xr::Posef>("aim", "Pointer pose", &hand_paths).map_err(map)?;
        let buttons = [
            actions.create_action::<bool>("face_one", "First face button", &hand_paths).map_err(map)?,
            actions.create_action::<bool>("face_two", "Second face button", &hand_paths).map_err(map)?,
            actions.create_action::<bool>("squeeze", "Grip", &hand_paths).map_err(map)?,
            actions.create_action::<bool>("trigger", "Trigger", &hand_paths).map_err(map)?,
            actions.create_action::<bool>("stick_click", "Thumbstick click", &hand_paths).map_err(map)?,
        ];
        let stick = actions.create_action::<xr::Vector2f>("stick", "Thumbstick", &hand_paths).map_err(map)?;
        for profile in ["/interaction_profiles/oculus/touch_controller",
            "/interaction_profiles/khr/simple_controller",
            "/interaction_profiles/valve/index_controller",
            "/interaction_profiles/microsoft/motion_controller"] {
            let mut bindings = vec![
                xr::Binding::new(&grip, instance.string_to_path("/user/hand/left/input/grip/pose").map_err(map)?),
                xr::Binding::new(&grip, instance.string_to_path("/user/hand/right/input/grip/pose").map_err(map)?),
                xr::Binding::new(&aim, instance.string_to_path("/user/hand/left/input/aim/pose").map_err(map)?),
                xr::Binding::new(&aim, instance.string_to_path("/user/hand/right/input/aim/pose").map_err(map)?),
            ];
            if profile == "/interaction_profiles/oculus/touch_controller" {
                for (action, path) in [
                    (&buttons[0], "/user/hand/left/input/x/click"),
                    (&buttons[0], "/user/hand/right/input/a/click"),
                    (&buttons[1], "/user/hand/left/input/y/click"),
                    (&buttons[1], "/user/hand/right/input/b/click"),
                    (&buttons[2], "/user/hand/left/input/squeeze/value"),
                    (&buttons[2], "/user/hand/right/input/squeeze/value"),
                    (&buttons[3], "/user/hand/left/input/trigger/value"),
                    (&buttons[3], "/user/hand/right/input/trigger/value"),
                    (&buttons[4], "/user/hand/left/input/thumbstick/click"),
                    (&buttons[4], "/user/hand/right/input/thumbstick/click"),
                ] {
                    bindings.push(xr::Binding::new(action, instance.string_to_path(path).map_err(map)?));
                }
                for path in ["/user/hand/left/input/thumbstick", "/user/hand/right/input/thumbstick"] {
                    bindings.push(xr::Binding::new(&stick, instance.string_to_path(path).map_err(map)?));
                }
            } else {
                let inputs: &[(usize, &str)] = match profile {
                    "/interaction_profiles/khr/simple_controller" => &[
                        (3, "select/click"), (1, "menu/click"),
                    ],
                    "/interaction_profiles/valve/index_controller" => &[
                        (0, "a/click"), (1, "b/click"), (2, "squeeze/value"),
                        (3, "trigger/value"), (4, "thumbstick/click"),
                    ],
                    _ => &[(1, "menu/click"), (2, "squeeze/click"),
                        (3, "trigger/value"), (4, "thumbstick/click")],
                };
                for hand in ["left", "right"] {
                    for &(action, input) in inputs {
                        let path = format!("/user/hand/{hand}/input/{input}");
                        bindings.push(xr::Binding::new(&buttons[action], instance.string_to_path(&path).map_err(map)?));
                    }
                    if profile != "/interaction_profiles/khr/simple_controller" {
                        let path = format!("/user/hand/{hand}/input/thumbstick");
                        bindings.push(xr::Binding::new(&stick, instance.string_to_path(&path).map_err(map)?));
                    }
                }
            }
            if let Err(e) = instance.suggest_interaction_profile_bindings(instance.string_to_path(profile).map_err(map)?, &bindings) {
                eprintln!("OpenXR bindings for {profile}: {e:?}");
            }
        }
        let hands = [
            grip.create_space(&session, hand_paths[0], xr::Posef::IDENTITY).map_err(map)?,
            grip.create_space(&session, hand_paths[1], xr::Posef::IDENTITY).map_err(map)?,
        ];
        let aims = [
            aim.create_space(&session, hand_paths[0], xr::Posef::IDENTITY).map_err(map)?,
            aim.create_space(&session, hand_paths[1], xr::Posef::IDENTITY).map_err(map)?,
        ];
        session.attach_action_sets(&[&actions]).map_err(map)?;

        let space = session.create_reference_space(xr::ReferenceSpaceType::LOCAL, xr::Posef::IDENTITY).map_err(map)?;
        let configs = instance.enumerate_view_configuration_views(system, xr::ViewConfigurationType::PRIMARY_STEREO).map_err(map)?;
        if configs.len() != 2 { return Err("OpenXR runtime does not provide stereo views".into()); }
        let formats = session.enumerate_swapchain_formats().map_err(map)?;
        // GL_SRGB8_ALPHA8 or GL_RGBA8; pixels supplied by the renderer are sRGB.
        let format = [0x8c43u32, 0x8058u32].into_iter().find(|f| formats.contains(f))
            .ok_or("OpenXR runtime has no RGBA8 swapchain format")?;
        let mut eyes = Vec::new();
        for config in configs {
            // Lowering the render scale can help the runtime meet its display
            // deadline on slower GPUs. Override with RUSTUDIO_XR_SCALE=1 for
            // the runtime's full recommended resolution.
            let scale = std::env::var("RUSTUDIO_XR_SCALE").ok()
                .and_then(|v| v.parse::<f32>().ok()).filter(|v| v.is_finite())
                .unwrap_or(0.8).clamp(0.5, 1.0);
            let size = [
                (config.recommended_image_rect_width as f32 * scale).round().max(1.0) as u32,
                (config.recommended_image_rect_height as f32 * scale).round().max(1.0) as u32,
            ];
            let chain = session.create_swapchain(&xr::SwapchainCreateInfo {
                create_flags: Default::default(), usage_flags: xr::SwapchainUsageFlags::COLOR_ATTACHMENT
                    | xr::SwapchainUsageFlags::TRANSFER_DST,
                format, sample_count: 1, width: size[0], height: size[1],
                face_count: 1, array_size: 1, mip_count: 1,
            }).map_err(map)?;
            let images = chain.enumerate_images().map_err(map)?;
            eyes.push(Eye { chain, images, size });
        }
        let blend = *instance.enumerate_environment_blend_modes(system, xr::ViewConfigurationType::PRIMARY_STEREO)
            .map_err(map)?.first().ok_or("No OpenXR blend mode")?;
        drop(_current);
        rustudio_engine::vr::set_device_name(device_name);
        Ok(Self {
            handles: Some(XrHandles {
                instance, session, waiter, stream, space, eyes, actions, grip, aim, hands, aims, hand_paths, buttons, stick,
            }),
            blend,
            running: false,
            upload: None,
            state: xr::SessionState::IDLE,
            _gl: gl,
        })
    }
    /// Poll lifecycle events and submit one stereo frame. Returning false means
    /// the runtime has requested exit or loss recovery.
    pub(crate) fn frame(&mut self, mut render: impl FnMut(usize, xr::View, &[xr::View], [u32; 2]) -> Result<crate::game_view::XrReadback, String>) -> Result<bool, String> {
        let _current = Current::bind(&self._gl)?;
        let h = self.handles.as_mut().ok_or("OpenXR session already shut down")?;
        let map = |e: xr::sys::Result| format!("OpenXR: {e:?}");
        let mut buffer = xr::EventDataBuffer::new();
        while let Some(event) = h.instance.poll_event(&mut buffer).map_err(map)? {
            match event {
                xr::Event::SessionStateChanged(e) => {
                    self.state = e.state();
                    match self.state {
                        xr::SessionState::READY => {
                            h.session.begin(xr::ViewConfigurationType::PRIMARY_STEREO).map_err(map)?;
                            self.running = true;
                        }
                        xr::SessionState::STOPPING => {
                            self.running = false;
                            h.session.end().map_err(map)?;
                        }
                        xr::SessionState::EXITING | xr::SessionState::LOSS_PENDING => return Ok(false),
                        _ => {}
                    }
                }
                xr::Event::InstanceLossPending(_) => return Ok(false),
                _ => {}
            }
        }
        if !self.running { return Ok(true); }
        let state = h.waiter.wait().map_err(map)?;
        h.stream.begin().map_err(map)?;
        let time = state.predicted_display_time;
        if !state.should_render {
            h.stream.end(time, self.blend, &[]).map_err(map)?;
            return Ok(true);
        }
        let result = (|| -> Result<Vec<xr::View>, String> {
            let (flags, views) = h.session.locate_views(xr::ViewConfigurationType::PRIMARY_STEREO, time, &h.space).map_err(map)?;
            if !flags.contains(xr::ViewStateFlags::POSITION_VALID | xr::ViewStateFlags::ORIENTATION_VALID)
                || views.len() != h.eyes.len() { return Ok(Vec::new()); }
            let pose = |p: xr::Posef| {
                let q = glam::Quat::from_xyzw(p.orientation.x, p.orientation.y, p.orientation.z, p.orientation.w).normalize();
                rustudio_core::math::Xform {
                    pos: glam::Vec3::new(p.position.x, p.position.y, p.position.z) / 0.3,
                    rot: glam::Mat3::from_quat(q),
                }
            };
            let mut head = pose(views[0].pose);
            let right = pose(views[1].pose);
            let quat = glam::Quat::from_mat3(&head.rot).slerp(glam::Quat::from_mat3(&right.rot), 0.5);
            head.rot = glam::Mat3::from_quat(quat);
            head.pos = (head.pos + pose(views[1].pose).pos) * 0.5;
            let mut poses = [Some(head), None, None];
            let mut aims = [None; 2];
            rustudio_engine::vr::publish(poses);
            rustudio_engine::vr::publish_controls(rustudio_engine::vr::Controls::default());
            if h.session.sync_actions(&[(&h.actions).into()]).is_ok() {
                let mut controls = rustudio_engine::vr::Controls::default();
                // A/B/X/Y, L1/L2/R1/R2 and stick clicks.
                for (action, hand, bit) in [
                    (0, 1, 0), (1, 1, 1), (0, 0, 2), (1, 0, 3),
                    (2, 0, 4), (3, 0, 5), (2, 1, 6), (3, 1, 7),
                    (4, 0, 8), (4, 1, 9),
                ] {
                    if h.buttons[action].state(&h.session, h.hand_paths[hand])
                        .is_ok_and(|s| s.is_active && s.current_state) {
                        controls.buttons |= 1 << bit;
                    }
                }
                for i in 0..2 {
                    if h.aim.is_active(&h.session, h.hand_paths[i]).unwrap_or(false) {
                        if let Ok(location) = h.aims[i].locate(&h.space, time) {
                            if location.location_flags.contains(xr::SpaceLocationFlags::POSITION_VALID | xr::SpaceLocationFlags::ORIENTATION_VALID) {
                                aims[i] = Some(pose(location.pose));
                            }
                        }
                    }
                    if let Ok(s) = h.stick.state(&h.session, h.hand_paths[i]) {
                        if s.is_active { controls.sticks[i] = glam::Vec2::new(s.current_state.x, s.current_state.y); }
                    }
                }
                rustudio_engine::vr::publish_controls(controls);
                for i in 0..2 {
                    if h.grip.is_active(&h.session, h.hand_paths[i]).unwrap_or(false) {
                        if let Ok(location) = h.hands[i].locate(&h.space, time) {
                            if location.location_flags.contains(xr::SpaceLocationFlags::POSITION_VALID | xr::SpaceLocationFlags::ORIENTATION_VALID) {
                                poses[i + 1] = Some(pose(location.pose));
                            }
                        }
                    }
                }
            }
            rustudio_engine::vr::publish(poses);
            rustudio_engine::vr::publish_aims(aims);

            let mut readbacks = Vec::with_capacity(views.len());
            for (i, view) in views.iter().enumerate() {
                readbacks.push(render(i, *view, &views, h.eyes[i].size)?);
            }
            if let Some(first) = readbacks.first() { first.wait()?; }
            for (i, readback) in readbacks.into_iter().enumerate() {
                let eye = &mut h.eyes[i];
                let index = eye.chain.acquire_image().map_err(map)? as usize;
                // Always release the acquired swapchain image, even if wait/bind/upload fails.
                let upload_res: Result<u32, String> = (|| {
                    eye.chain.wait_image(xr::Duration::INFINITE).map_err(map)?;
                    let _upload_context = Current::bind(&self._gl)?;
                    // Drain any prior unrelated GL error before uploading.
                    while unsafe { glGetError() } != 0 {}
                    let destination = eye.images[index];
                    if self.upload.is_none() { self.upload = Some(GlUpload::new()); }
                    let upload = self.upload.as_mut().unwrap();
                    readback.with_mapped(|data, row, bgra, size| {
                        let fast = upload.as_mut().is_some_and(|u| u.upload(data, row, bgra, size, destination));
                        if !fast { upload_fallback(data, row, bgra, size, destination); }
                        Ok(())
                    })?;
                    Ok(unsafe { glGetError() })
                })();
                let release_res = eye.chain.release_image().map_err(map);
                let error = upload_res?;
                release_res?;
                if error != 0 { return Err(format!("OpenGL upload failed: {error:#x}")); }
            }
            Ok(views)
        })();
        match result {
            Ok(views) if views.len() == h.eyes.len() => {
                let layers: Vec<_> = views.iter().zip(&h.eyes).map(|(view, eye)|
                    xr::CompositionLayerProjectionView::new().pose(view.pose).fov(view.fov)
                        .sub_image(xr::SwapchainSubImage::new().swapchain(&eye.chain).image_array_index(0)
                            .image_rect(xr::Rect2Di { offset: xr::Offset2Di { x: 0, y: 0 },
                                extent: xr::Extent2Di { width: eye.size[0] as i32, height: eye.size[1] as i32 } }))).collect();
                h.stream.end(time, self.blend, &[&xr::CompositionLayerProjection::new().space(&h.space).views(&layers)]).map_err(map)?;
                Ok(true)
            }
            Ok(_) => { h.stream.end(time, self.blend, &[]).map_err(map)?; Ok(true) }
            Err(e) => { let _ = h.stream.end(time, self.blend, &[]); Err(e) }
        }
    }
}

impl Drop for VrSession {
    fn drop(&mut self) {
        // Keep the WGL context current while destroying GL upload objects,
        // ending an active session, and releasing OpenXR swapchains/session.
        let _current = Current::bind(&self._gl).ok();
        if let Some(Some(upload)) = self.upload.take() { upload.destroy(); }
        if let Some(h) = self.handles.take() {
            if self.running {
                let _ = h.session.end();
                self.running = false;
            }
            drop(h.eyes);
            drop(h.aims);
            drop(h.hands);
            drop(h.space);
            drop(h.stick);
            drop(h.buttons);
            drop(h.aim);
            drop(h.grip);
            drop(h.actions);
            drop(h.stream);
            drop(h.waiter);
            drop(h.session);
            drop(h.instance);
        }
    }
}

// The desktop renderer and OpenXR may both use WGL. Restore the caller's
// context after every XR operation, including errors.
thread_local! {
    static SESSION: std::cell::RefCell<Option<Presentation>> = const { std::cell::RefCell::new(None) };
    static FAILED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static UI: std::cell::RefCell<Option<(egui::Rect, Vec<egui::ClippedPrimitive>)>> = const { std::cell::RefCell::new(None) };
    static UI_CONTEXT: std::cell::RefCell<Option<egui::Context>> = const { std::cell::RefCell::new(None) };
    static BAR_UI: std::cell::RefCell<Option<(egui::Rect, Vec<egui::ClippedPrimitive>)>> = const { std::cell::RefCell::new(None) };
    static COMPOSITES: std::cell::RefCell<[Option<(wgpu::Texture, [u32; 2], wgpu::TextureFormat)>; 2]>
        = const { std::cell::RefCell::new([None, None]) };
    static READBACKS: std::cell::RefCell<[Option<wgpu::Buffer>; 2]> = const { std::cell::RefCell::new([None, None]) };
    static POINTER: std::cell::Cell<Option<(glam::Vec2, bool)>> = const { std::cell::Cell::new(None) };
    static POINTER_BAR: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static POINTER_PREVIOUS: std::cell::Cell<Option<(glam::Vec2, bool)>> = const { std::cell::Cell::new(None) };
    // The desktop samples a stable copy of the submitted eye. Keeping it
    // separate from the compositor avoids sampling a reused render target.
    static DESKTOP_COPY: std::cell::RefCell<Option<(wgpu::Texture, [u32; 2], wgpu::TextureFormat, egui::TextureId)>>
        = const { std::cell::RefCell::new(None) };
    static MIRROR_READY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static MIRROR_VIEW: std::cell::RefCell<Option<(rustudio_render::camera::Camera, glam::Mat4, [u32; 2])>>
        = const { std::cell::RefCell::new(None) };
}
use egui_wgpu::wgpu;
pub fn active() -> bool { SESSION.with(|s| s.borrow().is_some()) }
pub fn mirror_ray(rect: egui::Rect, p: egui::Pos2) -> Option<rustudio_core::math::Ray> {
    MIRROR_VIEW.with(|v| {
        let v = v.borrow();
        let (camera, projection, size) = v.as_ref()?;
        let uv = crate::game_view::mirror_uv(rect, *size);
        let u = uv.left() + (p.x - rect.left()) / rect.width().max(1.0) * uv.width();
        let y = uv.top() + (p.y - rect.top()) / rect.height().max(1.0) * uv.height();
        let q = projection.inverse() * glam::Vec4::new(u * 2.0 - 1.0, 1.0 - y * 2.0, 1.0, 1.0);
        let basis = glam::Mat3::from_cols(camera.right(), camera.up(), -camera.forward());
        Some(rustudio_core::math::Ray { origin: camera.pos, dir: (basis * q.truncate()).normalize_or(camera.forward()) })
    })
}
pub(crate) fn readback_buffer(device: &wgpu::Device, eye: usize, size: u64) -> wgpu::Buffer {
    READBACKS.with(|slots| {
        let cached = slots.borrow_mut()[eye].take();
        cached.filter(|b| b.size() == size).unwrap_or_else(|| device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("OpenXR readback"), size,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ, mapped_at_creation: false,
        }))
    })
}
pub(crate) fn recycle_readback(eye: usize, buffer: wgpu::Buffer) {
    READBACKS.with(|slots| slots.borrow_mut()[eye] = Some(buffer));
}

pub fn cache_ui(ctx: &egui::Context, painter: &egui::Painter, from: egui::layers::ShapeIdx, rect: egui::Rect) {
    if !SESSION.with(|s| s.borrow().is_some()) { return; }
    // Head tracking must keep presenting even when the desktop UI is idle.
    ctx.request_repaint();
    UI_CONTEXT.with(|c| *c.borrow_mut() = Some(ctx.clone()));
    let shapes = ctx.graphics(|g| g.get(painter.layer_id()).map(|l|
        l.all_entries().skip(from.0).cloned().collect::<Vec<_>>()).unwrap_or_default());
    // Separate the Core UI's top bar from the stationary interface panel.
    // Egui may merge the bar and other text into one mesh, so split triangles.
    let mut body = Vec::new();
    let mut bar = Vec::new();
    let mut bounds = egui::Rect::NOTHING;
    let top = rect.top() + rustudio_core::mech::GUI_TOP_INSET;
    for job in ctx.tessellate(shapes, ctx.pixels_per_point()) {
        let egui::epaint::Primitive::Mesh(mesh) = &job.primitive else { body.push(job); continue };
        let mut bar_indices = Vec::new();
        let mut body_indices = Vec::new();
        for tri in mesh.indices.chunks_exact(3) {
            let y = tri.iter().map(|&i| mesh.vertices[i as usize].pos.y).sum::<f32>() / 3.0;
            if y >= rect.top() && y < top {
                bar_indices.extend_from_slice(tri);
                for &i in tri { bounds.extend_with(mesh.vertices[i as usize].pos); }
            } else { body_indices.extend_from_slice(tri); }
        }
        if !bar_indices.is_empty() {
            let mut m = mesh.clone();
            m.indices = bar_indices;
            bar.push(egui::ClippedPrimitive { clip_rect: job.clip_rect, primitive: egui::epaint::Primitive::Mesh(m) });
        }
        if !body_indices.is_empty() {
            let mut m = mesh.clone();
            m.indices = body_indices;
            body.push(egui::ClippedPrimitive { clip_rect: job.clip_rect, primitive: egui::epaint::Primitive::Mesh(m) });
        }
    }
    let bounds = bounds.intersect(rect);
    BAR_UI.with(|b| *b.borrow_mut() = bounds.is_positive().then_some((bounds, bar)));
    UI.with(|ui| *ui.borrow_mut() = Some((rect, body)));
}
/// The mirror already contains the spatial interface. Keep desktop input and
/// layout processing, but omit the duplicate screen-space paint.
pub fn hide_mirrored_ui(ctx: &egui::Context, painter: &egui::Painter, from: egui::layers::ShapeIdx) {
    if !MIRROR_READY.with(|r| r.get()) { return; }
    ctx.graphics_mut(|g| {
        let list = g.entry(painter.layer_id());
        for i in from.0..list.next_idx().0 { list.reset_shape(egui::layers::ShapeIdx(i)); }
    });
}
pub fn font_update() -> (u64, Option<[u32; 4]>) {
    UI_CONTEXT.with(|c| c.borrow().as_ref().map_or((0, None), |ctx| ctx.font_texture_update()))
}

fn project_panel_point(proj: glam::Mat4, rect: egui::Rect, size: [u32; 2], p: egui::Pos2) -> Option<egui::Pos2> {
    let x = (p.x - rect.left()) / rect.width() * 2.0 - 1.0;
    let y = 1.0 - (p.y - rect.top()) / rect.height() * 2.0;
    let q = proj * glam::Vec4::new(x, y, 0.0, 1.0);
    if !q.is_finite() || q.w <= 1e-4 {
        return None;
    }
    Some(egui::pos2(
        (q.x / q.w * 0.5 + 0.5) * size[0] as f32,
        (0.5 - q.y / q.w * 0.5) * size[1] as f32,
    ))
}

fn project_clip_rect(proj: glam::Mat4, rect: egui::Rect, clip: egui::Rect, size: [u32; 2], screen_rect: egui::Rect) -> Option<egui::Rect> {
    let corners = [
        clip.left_top(),
        clip.right_top(),
        clip.left_bottom(),
        clip.right_bottom(),
    ];
    let mut out = egui::Rect::NOTHING;
    for c in corners {
        out.extend_with(project_panel_point(proj, rect, size, c)?);
    }
    let out = out.intersect(screen_rect);
    out.is_positive().then_some(out)
}

pub fn composite_ui(rs: &egui_wgpu::RenderState, eye: usize, size: [u32; 2], image: egui::TextureId, ui_projection: glam::Mat4, bar_projection: glam::Mat4, lasers: [Option<[glam::Vec2; 2]>; 2]) -> Option<(wgpu::Texture, egui::TextureId)> {
    UI.with(|ui| {
        let ui = ui.borrow();
        let (rect, overlay) = ui.as_ref()?;
        if rect.width() <= 0.0 || rect.height() <= 0.0 { return None; }
        let screen_rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(size[0] as f32, size[1] as f32));
        let mut mesh = egui::epaint::Mesh::with_texture(image);
        mesh.add_rect_with_uv(screen_rect, egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)), egui::Color32::WHITE);
        let mut jobs = vec![egui::ClippedPrimitive { clip_rect: screen_rect, primitive: egui::epaint::Primitive::Mesh(mesh) }];
        for mut job in overlay.iter().cloned() {
            let Some(clip) = project_clip_rect(ui_projection, *rect, job.clip_rect, size, screen_rect) else { continue };
            job.clip_rect = clip;
            if let egui::epaint::Primitive::Mesh(ref mut m) = job.primitive {
                let mut valid = true;
                for v in &mut m.vertices {
                    if let Some(pos) = project_panel_point(ui_projection, *rect, size, v.pos) {
                        v.pos = pos;
                    } else {
                        valid = false;
                        break;
                    }
                }
                if valid { jobs.push(job); }
            }
        }
        BAR_UI.with(|bar| {
            let bar = bar.borrow();
            let Some((bounds, shapes)) = bar.as_ref() else { return };
            if bounds.width() <= 0.0 || bounds.height() <= 0.0 { return; }
            for mut job in shapes.iter().cloned() {
                let clip = job.clip_rect.intersect(*bounds);
                if !clip.is_positive() { continue; }
                let Some(projected_clip) = project_clip_rect(bar_projection, *bounds, clip, size, screen_rect) else { continue };
                job.clip_rect = projected_clip;
                if let egui::epaint::Primitive::Mesh(ref mut m) = job.primitive {
                    let mut valid = true;
                    for v in &mut m.vertices {
                        if let Some(pos) = project_panel_point(bar_projection, *bounds, size, v.pos) {
                            v.pos = pos;
                        } else {
                            valid = false;
                            break;
                        }
                    }
                    if valid { jobs.push(job); }
                }
            }
        });
        // Each controller has its own projected ray in each eye. Coordinates
        // are normalized screen positions, with Y pointing down.
        for (segment, color) in lasers.into_iter().zip([egui::Color32::from_rgb(55, 155, 255), egui::Color32::from_rgb(65, 230, 120)]) {
            let Some([a, b]) = segment else { continue };
            let to_pixel = |v: glam::Vec2| egui::pos2(v.x * size[0] as f32, v.y * size[1] as f32);
            let (a, b) = (to_pixel(a), to_pixel(b));
            let d = b - a;
            if d.length_sq() < 0.01 { continue; }
            let n = egui::vec2(-d.y, d.x).normalized() * 1.5;
            let mut line = egui::epaint::Mesh::default();
            let i = line.vertices.len() as u32;
            for v in [a+n, a-n, b-n, b+n] { line.colored_vertex(v, color); }
            line.add_triangle(i, i+1, i+2);
            line.add_triangle(i, i+2, i+3);
            jobs.push(egui::ClippedPrimitive { clip_rect: screen_rect, primitive: egui::epaint::Primitive::Mesh(line) });
        }
        if let Some((uv, _)) = POINTER.with(|p| p.get()) {
            let point = egui::pos2(rect.left() + uv.x * rect.width(), rect.top() + uv.y * rect.height());
            let center = if POINTER_BAR.with(|p| p.get()) {
                BAR_UI.with(|b| {
                    let b = b.borrow();
                    let Some((bounds, _)) = b.as_ref() else { return project_panel_point(ui_projection, *rect, size, point) };
                    if bounds.width() <= 0.0 || bounds.height() <= 0.0 { return None; }
                    project_panel_point(bar_projection, *bounds, size, point)
                })
            } else { project_panel_point(ui_projection, *rect, size, point) };
            if let Some(center) = center {
                let mut cursor = egui::epaint::Mesh::default();
                for (radius, color) in [(7.0, egui::Color32::BLACK), (5.0, egui::Color32::WHITE)] {
                    let base = cursor.vertices.len() as u32;
                    cursor.colored_vertex(center, color);
                    for i in 0..16 {
                        let a = i as f32 * std::f32::consts::TAU / 16.0;
                        cursor.colored_vertex(center + egui::vec2(a.cos(), a.sin()) * radius, color);
                    }
                    for i in 0..16 { cursor.add_triangle(base, base + 1 + i, base + 1 + (i + 1) % 16); }
                }
                jobs.push(egui::ClippedPrimitive { clip_rect: screen_rect, primitive: egui::epaint::Primitive::Mesh(cursor) });
            }
        }
        COMPOSITES.with(|slots| {
            let mut slots = slots.borrow_mut();
            let recreated = slots[eye].as_ref().is_none_or(|(_, s, f)| *s != size || *f != rs.target_format);
            if recreated {
                slots[eye] = Some((rs.device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("OpenXR interface composite"),
                    size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
                    mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2,
                    format: rs.target_format, usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                }), size, rs.target_format));
            }
            let texture = slots[eye].as_ref()?.0.clone();
            let view = texture.create_view(&Default::default());
            let screen = egui_wgpu::ScreenDescriptor { size_in_pixels: size, pixels_per_point: 1.0 };
            let mut encoder = rs.device.create_command_encoder(&Default::default());
            let mut renderer = rs.renderer.write();
            let mirror_id = image;
            let extra = renderer.update_buffers(&rs.device, &rs.queue, &mut encoder, &jobs, &screen);
            {
                let pass = wgpu::RenderPassDescriptor {
                    label: Some("OpenXR interface"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view, resolve_target: None, depth_slice: None,
                        ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                    })], ..Default::default()
                };
                renderer.render_to_texture(&rs.device, &mut encoder, &texture, pass, &jobs, &screen);
            }
            let mirror_id = if eye == 1 {
                DESKTOP_COPY.with(|copy| {
                    let mut copy = copy.borrow_mut();
                    let recreate = copy.as_ref().is_none_or(|(_, sz, fmt, _)| *sz != size || *fmt != rs.target_format);
                    if recreate {
                        let dest = rs.device.create_texture(&wgpu::TextureDescriptor {
                            label: Some("OpenXR desktop mirror"),
                            size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
                            mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2,
                            format: rs.target_format, usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
                            view_formats: &[],
                        });
                        let view = dest.create_view(&Default::default());
                        let id = match copy.as_ref() {
                            Some((_, _, _, id)) => {
                                renderer.update_egui_texture_from_wgpu_texture(&rs.device, &view, wgpu::FilterMode::Linear, *id);
                                *id
                            }
                            None => renderer.register_native_texture(&rs.device, &view, wgpu::FilterMode::Linear),
                        };
                        *copy = Some((dest, size, rs.target_format, id));
                    }
                    let (dest, _, _, id) = copy.as_ref().unwrap();
                    encoder.copy_texture_to_texture(texture.as_image_copy(), dest.as_image_copy(),
                        wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 });
                    *id
                })
            } else { mirror_id };
            rs.queue.submit(extra.into_iter().chain([encoder.finish()]));
            if eye == 1 { MIRROR_READY.with(|r| r.set(true)); }
            Some((texture, mirror_id))
        })
    })
}
struct Presentation {
    session: VrSession,
    initialized: bool,
    panel: Option<Panel>,
    bar: Option<Panel>,
}
#[derive(Clone, Copy)]
struct Panel {
    anchor: rustudio_core::math::Xform,
    origin: rustudio_core::math::Xform,
    half_size: glam::Vec2,
    updated: rustudio_core::time::Instant,
}

fn update_pointer(panel: Panel, bar: Panel) {
    let hit = |pose: rustudio_core::math::Xform, panel: Panel, y: f32| {
        let ray = panel.anchor.to_local(&pose);
        let dir = -ray.rot.z_axis;
        if dir.z.abs() < 1e-5 { return None; }
        let t = (-2.0 / 0.3 - ray.pos.z) / dir.z;
        if t <= 0.0 { return None; }
        let hit = ray.pos + dir * t;
        let uv = glam::Vec2::new(0.5 + hit.x / (2.0 * panel.half_size.x),
            0.5 - (hit.y - y) / (2.0 * panel.half_size.y));
        ((0.0..=1.0).contains(&uv.x) && (0.0..=1.0).contains(&uv.y)).then_some((uv, t))
    };
    let bar_uv = BAR_UI.with(|b| b.borrow().as_ref().map(|(r, _)| *r));
    let rect = UI.with(|u| u.borrow().as_ref().map(|(r, _)| *r));
    let mut candidates = Vec::new();
    for (hand, bit) in [(1, 7), (0, 5)] {
        let Some(pose) = rustudio_engine::vr::aim(hand) else { continue };
        let bar_hit = bar_uv.zip(rect).and_then(|(bounds, rect)| {
            let (uv, t) = hit(pose, bar, -1.7)?;
            let p = bounds.min + egui::vec2(uv.x * bounds.width(), uv.y * bounds.height());
            Some((glam::Vec2::new((p.x-rect.left())/rect.width(), (p.y-rect.top())/rect.height()), t, true))
        });
        let panel_hit = hit(pose, panel, 0.0).map(|(uv, t)| (uv, t, false));
        if let Some((uv, t, is_bar)) = bar_hit.or(panel_hit) {
            let down = rustudio_engine::vr::controls().is_some_and(|c| c.buttons & (1 << bit) != 0);
            candidates.push((uv, t, is_bar, down));
        }
    }
    // Prefer a bar hit, then the right hand when both hit the same surface.
    let chosen = candidates.iter().find(|(_, _, bar, _)| *bar).or_else(|| candidates.first());
    POINTER_BAR.with(|p| p.set(chosen.is_some_and(|(_, _, bar, _)| *bar)));
    POINTER.with(|p| p.set(chosen.map(|(uv, _, _, down)| (*uv, *down))));
}

/// Deliver a controller trigger as a GUI interaction on the spatial panel.
pub fn pointer_event(rect: egui::Rect) -> Option<(u32, u8, egui::Pos2)> {
    POINTER.with(|p| POINTER_PREVIOUS.with(|previous| {
        let current = p.get();
        let old = previous.replace(current);
        let (uv, phase) = match (old, current) {
            (_, Some((uv, true))) if old.is_none_or(|(_, down)| !down) => (uv, 0),
            (_, Some((uv, true))) => (uv, 1),
            (Some((uv, true)), _) => (current.map_or(uv, |(p, _)| p), 2),
            _ => return None,
        };
        Some((u32::MAX - 1, phase, egui::pos2(rect.left() + uv.x * rect.width(), rect.top() + uv.y * rect.height())))
    }))
}
fn xr_enabled_by_env_value(val: Option<&std::ffi::OsStr>) -> bool {
    let Some(v) = val else { return false };
    let s = v.to_string_lossy();
    let trimmed = s.trim();
    !trimmed.is_empty()
        && !trimmed.eq_ignore_ascii_case("0")
        && !trimmed.eq_ignore_ascii_case("false")
        && !trimmed.eq_ignore_ascii_case("no")
        && !trimmed.eq_ignore_ascii_case("off")
}

fn xr_enabled_by_env() -> bool {
    xr_enabled_by_env_value(std::env::var_os("RUSTUDIO_ENABLE_OPENXR").as_deref())
}

pub fn stop(rs: Option<&egui_wgpu::RenderState>) {
    rustudio_engine::vr::clear();
    SESSION.with(|s| { s.borrow_mut().take(); });
    UI.with(|ui| { ui.borrow_mut().take(); });
    BAR_UI.with(|ui| { ui.borrow_mut().take(); });
    UI_CONTEXT.with(|c| { c.borrow_mut().take(); });
    COMPOSITES.with(|slots| { *slots.borrow_mut() = [None, None]; });
    let old_copy = DESKTOP_COPY.with(|copy| copy.borrow_mut().take());
    if let (Some(rs), Some((_, _, _, id))) = (rs, old_copy) {
        rs.renderer.write().free_texture(&id);
    }
    READBACKS.with(|slots| { *slots.borrow_mut() = [None, None]; });
    POINTER.with(|p| p.set(None));
    POINTER_BAR.with(|p| p.set(false));
    POINTER_PREVIOUS.with(|p| p.set(None));
    MIRROR_READY.with(|r| r.set(false));
    MIRROR_VIEW.with(|v| { v.borrow_mut().take(); });
    FAILED.with(|f| f.set(false));
}
pub fn present(game: &mut crate::game::Game, client: Option<usize>) -> Option<(egui::TextureId, [u32; 2])> {
    MIRROR_READY.with(|r| r.set(false));
    MIRROR_VIEW.with(|v| { v.borrow_mut().take(); });
    if game.render_state.is_none() || game.renderer.is_none() { return None; }
    if FAILED.with(|f| f.get()) || !xr_enabled_by_env() { return None; }
    SESSION.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot.is_none() {
            match VrSession::new() {
                Ok(session) => *slot = Some(Presentation { session, initialized: false, panel: None, bar: None }),
                Err(e) => { eprintln!("OpenXR unavailable; continuing in desktop mode: {e}"); FAILED.with(|f| f.set(true)); return None; }
            }
        }
        let p = slot.as_mut().unwrap();
        let base = game.cam.clone();
        let initialized = &mut p.initialized;
        let panel = &mut p.panel;
        let bar = &mut p.bar;
        let mut mirror = None;
        let mut highlights = Vec::new();
        let result = p.session.frame(|eye, view, views, size| {
            use rustudio_core::math::Xform;
            let pose = |v: xr::View| Xform {
                pos: glam::Vec3::new(v.pose.position.x, v.pose.position.y, v.pose.position.z) / 0.3,
                rot: glam::Mat3::from_quat(glam::Quat::from_xyzw(v.pose.orientation.x, v.pose.orientation.y, v.pose.orientation.z, v.pose.orientation.w).normalize()),
            };
            if !*initialized {
                rustudio_engine::vr::recenter();
                *initialized = true;
            }
            let eye_pose = pose(view);
            let local = rustudio_engine::vr::origin().to_local(&eye_pose);
            let head = rustudio_engine::vr::pose("Head").unwrap_or(local);
            let (locked, scale) = game.xr_head_settings();
            let local = if locked { local } else { head.to_local(&local) };
            let basis = glam::Mat3::from_cols(base.right(), base.up(), -base.forward());
            let mut camera = base.clone();
            camera.pos = base.pos + basis * (local.pos * scale);
            camera.set_rotation(basis * local.rot);
            let f = view.fov;
            let (l, r, d, u) = (f.angle_left.tan(), f.angle_right.tan(), f.angle_down.tan(), f.angle_up.tan());
            let projection = glam::Mat4::from_cols_array(&[
                2.0/(r-l),0.0,0.0,0.0, 0.0,2.0/(u-d),0.0,0.0,
                (r+l)/(r-l),(u+d)/(u-d),0.0,-1.0, 0.0,0.0,rustudio_core::mech::NEAR,0.0
            ]);
            if eye == 1 {
                MIRROR_VIEW.with(|v| *v.borrow_mut() = Some((camera.clone(), projection, size)));
            }
            // Keep the interface in tracking space as the head moves. Recenter
            // moves the panel along with the new tracking origin.
            let origin = rustudio_engine::vr::origin();
            let half_w = views.iter().map(|v| (v.fov.angle_right.tan() - v.fov.angle_left.tan()) * 0.5).sum::<f32>() * 0.5;
            let half_h = views.iter().map(|v| (v.fov.angle_up.tan() - v.fov.angle_down.tan()) * 0.5).sum::<f32>() * 0.5;
            let distance = 2.0 / 0.3;
            if panel.as_ref().is_none_or(|p| p.origin.pos != origin.pos || p.origin.rot != origin.rot) {
                *panel = Some(Panel { anchor: head, origin, half_size: glam::Vec2::ONE, updated: rustudio_core::time::Instant::now() });
            }
            // Update after the UI is first laid out and whenever the window resizes.
            let aspect = UI.with(|ui| ui.borrow().as_ref().map(|(r, _)| r.width() / r.height().max(1.0)))
                .filter(|a| a.is_finite() && *a > 0.0).unwrap_or(16.0 / 9.0);
            let h = (half_h * distance * rustudio_core::mech::XR_UI_HEIGHT_FRACTION)
                .min(half_w * distance * rustudio_core::mech::XR_UI_WIDTH_FRACTION / aspect);
            // The main Core UI remains in its original tracking-space position.
            let p = panel.as_mut().unwrap();
            p.half_size = glam::Vec2::new(h * aspect, h);
            if bar.as_ref().is_none_or(|b| b.origin.pos != origin.pos || b.origin.rot != origin.rot) {
                *bar = Some(Panel { anchor: head, origin, half_size: glam::Vec2::ONE, updated: rustudio_core::time::Instant::now() });
            }
            let b = bar.as_mut().unwrap();
            if eye == 0 {
                let now = rustudio_core::time::Instant::now();
                let dt = now.duration_since(b.updated).as_secs_f32().min(0.1);
                b.updated = now;
                let follow = 1.0 - (-dt / rustudio_core::mech::XR_PANEL_FOLLOW_SECONDS).exp();
                b.anchor.pos = b.anchor.pos.lerp(head.pos, follow);
                let current = glam::Quat::from_mat3(&b.anchor.rot);
                let target = glam::Quat::from_mat3(&head.rot);
                b.anchor.rot = glam::Mat3::from_quat(current.slerp(target, follow));
            }
            let bar_aspect = BAR_UI.with(|ui| ui.borrow().as_ref().map(|(r, _)| r.width() / r.height().max(1.0))).unwrap_or(8.0).max(1.0);
            b.half_size = glam::Vec2::new(p.half_size.x * 0.65, p.half_size.x * 0.65 / bar_aspect);
            let panel = panel.as_ref().unwrap();
            let bar = bar.as_ref().unwrap();
            if eye == 0 { update_pointer(*panel, *bar); }
            let eye_in_panel = panel.anchor.to_local(&origin.to_local(&eye_pose));
            let eye_matrix = glam::Mat4::from_rotation_translation(glam::Quat::from_mat3(&eye_in_panel.rot), eye_in_panel.pos);
            let plane = glam::Mat4::from_scale_rotation_translation(
                glam::Vec3::new(panel.half_size.x, panel.half_size.y, 1.0), glam::Quat::IDENTITY, glam::Vec3::new(0.0, 0.0, -distance));
            let ui_projection = projection * eye_matrix.inverse() * plane;
            let bar_eye = bar.anchor.to_local(&origin.to_local(&eye_pose));
            let bar_eye = glam::Mat4::from_rotation_translation(glam::Quat::from_mat3(&bar_eye.rot), bar_eye.pos);
            let bar_plane = glam::Mat4::from_scale_rotation_translation(
                glam::Vec3::new(bar.half_size.x, bar.half_size.y, 1.0), glam::Quat::IDENTITY,
                glam::Vec3::new(0.0, -1.7, -distance));
            let bar_projection = projection * bar_eye.inverse() * bar_plane;
            let lasers = [0, 1].map(|hand| {
                let ray = panel.anchor.to_local(&rustudio_engine::vr::aim(hand)?);
                let dir = -ray.rot.z_axis;
                let plane_z = -distance;
                let t = if dir.z.abs() > 1e-5 { (plane_z - ray.pos.z) / dir.z } else { -1.0 };
                let end = ray.pos + dir * if t > 0.0 { t.min(40.0) } else { 12.0 };
                let inv = eye_matrix.inverse();
                let mut a = inv.transform_point3(ray.pos);
                let mut b = inv.transform_point3(end);
                // Clip the segment against the eye's near plane before projection.
                let near = -0.05;
                if a.z >= near && b.z >= near { return None; }
                if a.z >= near { a = a.lerp(b, (near-a.z)/(b.z-a.z)); }
                if b.z >= near { b = b.lerp(a, (near-b.z)/(a.z-b.z)); }
                let project = |p: glam::Vec3| {
                    let q = projection * p.extend(1.0);
                    glam::Vec2::new(0.5 + 0.5*q.x/q.w, 0.5 - 0.5*q.y/q.w)
                };
                Some([project(a), project(b)])
            });
                    if eye == 0 { highlights = game.xr_highlights(); }
                    let (pixels, id) = game.xr_eye_pixels(eye, camera, projection, ui_projection, bar_projection, lasers, &highlights, size, client)?;
                    if eye == 1 { mirror = Some((id, size)); }
                    Ok(pixels)
        });
        match result {
            Ok(true) => mirror,
            Ok(false) => { rustudio_engine::vr::clear(); slot.take(); FAILED.with(|f| f.set(true)); None }
            Err(e) => { rustudio_engine::vr::clear(); eprintln!("OpenXR frame: {e}"); slot.take(); FAILED.with(|f| f.set(true)); None }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn openxr_is_opt_in_by_env() {
        assert!(!xr_enabled_by_env_value(None));
        assert!(!xr_enabled_by_env_value(Some(OsStr::new(""))));
        assert!(!xr_enabled_by_env_value(Some(OsStr::new("0"))));
        assert!(!xr_enabled_by_env_value(Some(OsStr::new("false"))));
        assert!(!xr_enabled_by_env_value(Some(OsStr::new("OFF"))));
        assert!(!xr_enabled_by_env_value(Some(OsStr::new("no"))));
        assert!(xr_enabled_by_env_value(Some(OsStr::new("1"))));
        assert!(xr_enabled_by_env_value(Some(OsStr::new("true"))));
    }

    #[test]
    fn project_panel_point_culls_points_behind_eye() {
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(100.0, 100.0));
        let size = [200, 200];
        let in_front = glam::Mat4::IDENTITY;
        let p = project_panel_point(in_front, rect, size, egui::pos2(50.0, 50.0)).unwrap();
        assert!((p.x - 100.0).abs() < 1e-4 && (p.y - 100.0).abs() < 1e-4);

        let behind = glam::Mat4::from_cols_array(&[
            1.0, 0.0, 0.0, 0.0,
            0.0, 1.0, 0.0, 0.0,
            0.0, 0.0, 1.0, 0.0,
            0.0, 0.0, 0.0, -1.0,
        ]);
        assert!(project_panel_point(behind, rect, size, egui::pos2(50.0, 50.0)).is_none());
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(200.0, 200.0));
        assert!(project_clip_rect(behind, rect, rect, size, screen).is_none());
    }
}
