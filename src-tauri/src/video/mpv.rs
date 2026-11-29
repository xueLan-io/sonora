//! Minimal dynamically loaded libmpv API. The render context stays on its own thread.
use std::{
    ffi::{c_char, c_void, CStr, CString},
    path::{Path, PathBuf},
    ptr,
    sync::Arc,
};

#[repr(C)]
pub struct RenderParam {
    pub kind: i32,
    pub data: *mut c_void,
}
#[repr(C)]
pub struct Event {
    pub id: i32,
    pub error: i32,
    pub userdata: u64,
    pub data: *mut c_void,
}
#[repr(C)]
struct EndFile {
    reason: i32,
    error: i32,
}

pub struct Api {
    library: *mut c_void,
    create: unsafe extern "C" fn() -> *mut c_void,
    initialize: unsafe extern "C" fn(*mut c_void) -> i32,
    destroy: unsafe extern "C" fn(*mut c_void),
    option: unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char) -> i32,
    property: unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char) -> i32,
    get: unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_char,
    free: unsafe extern "C" fn(*mut c_void),
    command: unsafe extern "C" fn(*mut c_void, *const *const c_char) -> i32,
    pub wait: unsafe extern "C" fn(*mut c_void, f64) -> *mut Event,
    render_create: unsafe extern "C" fn(*mut *mut c_void, *mut c_void, *mut RenderParam) -> i32,
    render_free: unsafe extern "C" fn(*mut c_void),
    render_update: unsafe extern "C" fn(*mut c_void) -> u64,
    render: unsafe extern "C" fn(*mut c_void, *mut RenderParam) -> i32,
    render_callback:
        unsafe extern "C" fn(*mut c_void, Option<unsafe extern "C" fn(*mut c_void)>, *mut c_void),
}
unsafe impl Send for Api {}
unsafe impl Sync for Api {}

#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn LoadLibraryW(path: *const u16) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const c_char) -> *mut c_void;
    fn FreeLibrary(module: *mut c_void) -> i32;
}

pub fn dll_path() -> Result<PathBuf, String> {
    if let Some(path) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|p| p.join("media/libmpv-2.dll")))
        .filter(|p| p.is_file())
    {
        return Ok(path);
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tools/video");
    let manifest: serde_json::Value = serde_json::from_slice(
        &std::fs::read(root.join("video-manifest.json"))
            .map_err(|_| "缺少视频内核组件，请使用完整便携包")?,
    )
    .map_err(|e| e.to_string())?;
    let path = root.join(manifest["dll"].as_str().ok_or("视频内核清单无效")?);
    if !path.is_file() {
        return Err("视频内核 DLL 不存在".into());
    }
    Ok(path)
}

impl Api {
    #[cfg(windows)]
    pub fn load() -> Result<Arc<Self>, String> {
        use std::os::windows::ffi::OsStrExt;
        let path = dll_path()?;
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let library = unsafe { LoadLibraryW(wide.as_ptr()) };
        if library.is_null() {
            return Err(format!(
                "无法加载视频内核：{}",
                std::io::Error::last_os_error()
            ));
        }
        macro_rules! symbol {
            ($name:literal,$ty:ty) => {{
                let address =
                    unsafe { GetProcAddress(library, concat!($name, "\0").as_ptr().cast()) };
                if address.is_null() {
                    unsafe { FreeLibrary(library) };
                    return Err(concat!("视频内核缺少接口：", $name).into());
                }
                unsafe { std::mem::transmute::<*mut c_void, $ty>(address) }
            }};
        }
        Ok(Arc::new(Self {
            library,
            create: symbol!("mpv_create", unsafe extern "C" fn() -> *mut c_void),
            initialize: symbol!("mpv_initialize", unsafe extern "C" fn(*mut c_void) -> i32),
            destroy: symbol!("mpv_terminate_destroy", unsafe extern "C" fn(*mut c_void)),
            option: symbol!(
                "mpv_set_option_string",
                unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char) -> i32
            ),
            property: symbol!(
                "mpv_set_property_string",
                unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char) -> i32
            ),
            get: symbol!(
                "mpv_get_property_string",
                unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_char
            ),
            free: symbol!("mpv_free", unsafe extern "C" fn(*mut c_void)),
            command: symbol!(
                "mpv_command",
                unsafe extern "C" fn(*mut c_void, *const *const c_char) -> i32
            ),
            wait: symbol!(
                "mpv_wait_event",
                unsafe extern "C" fn(*mut c_void, f64) -> *mut Event
            ),
            render_create: symbol!(
                "mpv_render_context_create",
                unsafe extern "C" fn(*mut *mut c_void, *mut c_void, *mut RenderParam) -> i32
            ),
            render_free: symbol!("mpv_render_context_free", unsafe extern "C" fn(*mut c_void)),
            render_update: symbol!(
                "mpv_render_context_update",
                unsafe extern "C" fn(*mut c_void) -> u64
            ),
            render: symbol!(
                "mpv_render_context_render",
                unsafe extern "C" fn(*mut c_void, *mut RenderParam) -> i32
            ),
            render_callback: symbol!(
                "mpv_render_context_set_update_callback",
                unsafe extern "C" fn(
                    *mut c_void,
                    Option<unsafe extern "C" fn(*mut c_void)>,
                    *mut c_void,
                )
            ),
        }))
    }
    #[cfg(not(windows))]
    pub fn load() -> Result<Arc<Self>, String> {
        Err("当前视频内核面向 Windows 便携版".into())
    }
}
impl Drop for Api {
    fn drop(&mut self) {
        #[cfg(windows)]
        unsafe {
            FreeLibrary(self.library);
        }
    }
}

pub struct Mpv {
    pub api: Arc<Api>,
    pub handle: *mut c_void,
}
unsafe impl Send for Mpv {}
unsafe impl Sync for Mpv {}

fn c(value: &str) -> Result<CString, String> {
    CString::new(value).map_err(|_| "路径或参数含空字符".into())
}
fn checked(code: i32) -> Result<(), String> {
    if code < 0 {
        Err(format!("视频内核操作失败（{code}）"))
    } else {
        Ok(())
    }
}

impl Mpv {
    pub fn new(audio: bool) -> Result<Arc<Self>, String> {
        let api = Api::load()?;
        let handle = unsafe { (api.create)() };
        if handle.is_null() {
            return Err("视频内核初始化失败".into());
        }
        let engine = Arc::new(Self { api, handle });
        for (key, value) in [
            ("config", "no"),
            ("load-scripts", "no"),
            ("osc", "no"),
            ("input-default-bindings", "no"),
            ("input-vo-keyboard", "no"),
            ("vo", "libmpv"),
            ("hwdec", "auto-safe"),
            ("keep-open", "yes"),
            ("idle", "yes"),
            ("terminal", "no"),
            ("audio-display", "no"),
            ("sub-auto", "no"),
            ("cache", "yes"),
            ("demuxer-max-bytes", "64MiB"),
            ("demuxer-max-back-bytes", "16MiB"),
            ("osd-level", "0"),
            ("demuxer-lavf-o", "protocol_whitelist=[file,pipe,fd]"),
            ("ao", if audio { "wasapi" } else { "null" }),
        ] {
            let (name, value) = (c(key)?, c(value)?);
            let result = unsafe { (engine.api.option)(handle, name.as_ptr(), value.as_ptr()) };
            // Scripting options are absent when this libmpv was built without scripting.
            if result == -5 && matches!(key, "load-scripts" | "osc") {
                continue;
            }
            checked(result).map_err(|error| format!("{key}: {error}"))?;
        }
        checked(unsafe { (engine.api.initialize)(handle) })?;
        Ok(engine)
    }
    pub fn set(&self, key: &str, value: impl ToString) -> Result<(), String> {
        let (k, v) = (c(key)?, c(&value.to_string())?);
        checked(unsafe { (self.api.property)(self.handle, k.as_ptr(), v.as_ptr()) })
    }
    pub fn get(&self, key: &str) -> Option<String> {
        let key = c(key).ok()?;
        let value = unsafe { (self.api.get)(self.handle, key.as_ptr()) };
        if value.is_null() {
            return None;
        }
        let result = unsafe { CStr::from_ptr(value) }
            .to_string_lossy()
            .into_owned();
        unsafe { (self.api.free)(value.cast()) };
        Some(result)
    }
    pub fn number(&self, key: &str) -> f64 {
        self.get(key)
            .and_then(|v| v.parse::<f64>().ok())
            .filter(|v| v.is_finite())
            .unwrap_or(0.)
    }
    pub fn flag(&self, key: &str) -> bool {
        self.get(key).as_deref() == Some("yes")
    }
    pub fn command(&self, args: &[&str]) -> Result<(), String> {
        let strings: Vec<CString> = args.iter().map(|s| c(s)).collect::<Result<_, _>>()?;
        let mut pointers: Vec<*const c_char> = strings.iter().map(|s| s.as_ptr()).collect();
        pointers.push(ptr::null());
        checked(unsafe { (self.api.command)(self.handle, pointers.as_ptr()) })
    }
    pub fn events(&self) -> Vec<(i32, i32)> {
        let mut events = Vec::new();
        loop {
            let event = unsafe { &*(self.api.wait)(self.handle, 0.) };
            if event.id == 0 {
                break;
            }
            let error = if event.id == 7 && !event.data.is_null() {
                let end = unsafe { &*event.data.cast::<EndFile>() };
                if end.reason == 4 {
                    end.error
                } else {
                    event.error
                }
            } else {
                event.error
            };
            events.push((event.id, error));
        }
        events
    }
    pub fn renderer(self: &Arc<Self>) -> Result<Renderer, String> {
        let mut context = ptr::null_mut();
        let mut params = [
            RenderParam {
                kind: 1,
                data: c"sw".as_ptr().cast_mut().cast(),
            },
            RenderParam {
                kind: 0,
                data: ptr::null_mut(),
            },
        ];
        checked(unsafe {
            (self.api.render_create)(&mut context, self.handle, params.as_mut_ptr())
        })?;
        Ok(Renderer {
            engine: self.clone(),
            context,
        })
    }
}
impl Drop for Mpv {
    fn drop(&mut self) {
        unsafe { (self.api.destroy)(self.handle) }
    }
}

pub struct Renderer {
    engine: Arc<Mpv>,
    context: *mut c_void,
}
impl Renderer {
    /// # Safety
    /// `data` must remain valid for `callback` until this renderer is dropped.
    pub unsafe fn callback(&self, callback: unsafe extern "C" fn(*mut c_void), data: *mut c_void) {
        unsafe { (self.engine.api.render_callback)(self.context, Some(callback), data) }
    }
    pub fn update(&self) -> bool {
        unsafe { (self.engine.api.render_update)(self.context) & 1 != 0 }
    }
    pub fn render(&self, width: u32, height: u32, buffer: &mut [u8]) -> Result<(), String> {
        let mut size = [width as i32, height as i32];
        let mut stride = (width * 4) as usize;
        let mut params = [
            RenderParam {
                kind: 17,
                data: size.as_mut_ptr().cast(),
            },
            RenderParam {
                kind: 18,
                data: c"rgb0".as_ptr().cast_mut().cast(),
            },
            RenderParam {
                kind: 19,
                data: (&mut stride as *mut usize).cast(),
            },
            RenderParam {
                kind: 20,
                data: buffer.as_mut_ptr().cast(),
            },
            RenderParam {
                kind: 0,
                data: ptr::null_mut(),
            },
        ];
        checked(unsafe { (self.engine.api.render)(self.context, params.as_mut_ptr()) })
    }
}
impl Drop for Renderer {
    fn drop(&mut self) {
        unsafe {
            (self.engine.api.render_callback)(self.context, None, ptr::null_mut());
            (self.engine.api.render_free)(self.context)
        }
    }
}
