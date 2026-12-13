//! 宿主的 N-API 函数表。
//!
//! 客户端主进程里跑的是 Node，所有能力都在 `napi_*` 这组 C 接口后面。
//! 这里按名字从 `QQNT.dll` / `node.dll` 的导出表里取函数地址 —— 不执行任何
//! 脚本，也不依赖宿主的模块系统，桥的全部动作都走这层原生调用。

use std::ffi::{c_char, c_void};
use std::sync::OnceLock;

pub type Env = *mut c_void;
pub type Value = *mut c_void;
pub type Ref = *mut c_void;
pub type Tsfn = *mut c_void;
pub type CallInfo = *mut c_void;
/// `napi_status`：0 为成功
pub type Status = i32;

/// 成功
pub const OK: Status = 0;

/// `napi_valuetype`
pub const T_UNDEFINED: i32 = 0;
pub const T_NULL: i32 = 1;
pub const T_BOOLEAN: i32 = 2;
pub const T_NUMBER: i32 = 3;
pub const T_STRING: i32 = 4;
pub const T_SYMBOL: i32 = 5;
pub const T_OBJECT: i32 = 6;
pub const T_FUNCTION: i32 = 7;
pub const T_BIGINT: i32 = 9;

/// `napi_threadsafe_function_call_mode`：阻塞投递，队列满了也等
pub const TSFN_BLOCKING: i32 = 0;

/// `napi_callback`：JS 侧调用我们造的函数据时进这里
pub type Callback = unsafe extern "system" fn(Env, CallInfo) -> Value;
/// `napi_finalize`
pub type Finalize = unsafe extern "system" fn(Env, *mut c_void, *mut c_void);
/// `napi_threadsafe_function_call_js`
pub type CallJs = unsafe extern "system" fn(Env, Value, *mut c_void, *mut c_void);

/// 整张表。字段顺序与 `node_api.h` 的声明一一对应，签名不能改。
pub struct Api {
    pub get_global: unsafe extern "system" fn(Env, *mut Value) -> Status,
    pub get_undefined: unsafe extern "system" fn(Env, *mut Value) -> Status,
    pub get_boolean: unsafe extern "system" fn(Env, bool, *mut Value) -> Status,
    pub get_named_property:
        unsafe extern "system" fn(Env, Value, *const c_char, *mut Value) -> Status,
    pub set_named_property: unsafe extern "system" fn(Env, Value, *const c_char, Value) -> Status,
    pub call_function:
        unsafe extern "system" fn(Env, Value, Value, usize, *const Value, *mut Value) -> Status,
    /// `napi_new_instance`：`new X()`。Map 这类构造器不带 `new` 会直接抛异常。
    pub new_instance:
        unsafe extern "system" fn(Env, Value, usize, *const Value, *mut Value) -> Status,
    pub create_string_utf8:
        unsafe extern "system" fn(Env, *const c_char, usize, *mut Value) -> Status,
    pub get_value_string_utf8:
        unsafe extern "system" fn(Env, Value, *mut c_char, usize, *mut usize) -> Status,
    pub create_double: unsafe extern "system" fn(Env, f64, *mut Value) -> Status,
    pub get_value_double: unsafe extern "system" fn(Env, Value, *mut f64) -> Status,
    pub create_int64: unsafe extern "system" fn(Env, i64, *mut Value) -> Status,
    pub get_value_bool: unsafe extern "system" fn(Env, Value, *mut bool) -> Status,
    pub get_value_bigint_int64:
        unsafe extern "system" fn(Env, Value, *mut i64, *mut bool) -> Status,
    pub create_object: unsafe extern "system" fn(Env, *mut Value) -> Status,
    pub create_array_with_length: unsafe extern "system" fn(Env, usize, *mut Value) -> Status,
    pub set_element: unsafe extern "system" fn(Env, Value, u32, Value) -> Status,
    pub get_element: unsafe extern "system" fn(Env, Value, u32, *mut Value) -> Status,
    pub get_array_length: unsafe extern "system" fn(Env, Value, *mut u32) -> Status,
    pub typeof_value: unsafe extern "system" fn(Env, Value, *mut i32) -> Status,
    pub is_array: unsafe extern "system" fn(Env, Value, *mut bool) -> Status,
    pub get_property_names: unsafe extern "system" fn(Env, Value, *mut Value) -> Status,
    pub create_function: unsafe extern "system" fn(
        Env,
        *const c_char,
        usize,
        Option<Callback>,
        *mut c_void,
        *mut Value,
    ) -> Status,
    pub get_cb_info: unsafe extern "system" fn(
        Env,
        CallInfo,
        *mut usize,
        *mut Value,
        *mut Value,
        *mut *mut c_void,
    ) -> Status,
    pub create_reference: unsafe extern "system" fn(Env, Value, u32, *mut Ref) -> Status,
    pub get_reference_value: unsafe extern "system" fn(Env, Ref, *mut Value) -> Status,
    #[allow(clippy::type_complexity)]
    pub create_threadsafe_function: unsafe extern "system" fn(
        Env,
        Value,
        Value,
        Value,
        usize,
        usize,
        *mut c_void,
        Option<Finalize>,
        *mut c_void,
        Option<CallJs>,
        *mut Tsfn,
    ) -> Status,
    pub call_threadsafe_function: unsafe extern "system" fn(Tsfn, *mut c_void, i32) -> Status,
}

/// 全局函数表：整个进程只加载一次。
pub fn api() -> Option<&'static Api> {
    static API: OnceLock<Option<Api>> = OnceLock::new();
    API.get_or_init(load).as_ref()
}

/// 加载失败时缺的那个符号名，用来写日志。
static MISSING: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

pub fn missing() -> Option<String> {
    MISSING.lock().ok().and_then(|slot| slot.clone())
}

fn load() -> Option<Api> {
    macro_rules! bind {
        ($name:literal) => {
            match symbol($name) {
                Some(address) => unsafe { std::mem::transmute(address) },
                None => {
                    if let Ok(mut slot) = MISSING.lock() {
                        *slot = Some($name.to_string());
                    }
                    return None;
                }
            }
        };
    }
    Some(Api {
        get_global: bind!("napi_get_global"),
        get_undefined: bind!("napi_get_undefined"),
        get_boolean: bind!("napi_get_boolean"),
        get_named_property: bind!("napi_get_named_property"),
        set_named_property: bind!("napi_set_named_property"),
        call_function: bind!("napi_call_function"),
        new_instance: bind!("napi_new_instance"),
        create_string_utf8: bind!("napi_create_string_utf8"),
        get_value_string_utf8: bind!("napi_get_value_string_utf8"),
        create_double: bind!("napi_create_double"),
        get_value_double: bind!("napi_get_value_double"),
        create_int64: bind!("napi_create_int64"),
        get_value_bool: bind!("napi_get_value_bool"),
        get_value_bigint_int64: bind!("napi_get_value_bigint_int64"),
        create_object: bind!("napi_create_object"),
        create_array_with_length: bind!("napi_create_array_with_length"),
        set_element: bind!("napi_set_element"),
        get_element: bind!("napi_get_element"),
        get_array_length: bind!("napi_get_array_length"),
        typeof_value: bind!("napi_typeof"),
        is_array: bind!("napi_is_array"),
        get_property_names: bind!("napi_get_property_names"),
        create_function: bind!("napi_create_function"),
        get_cb_info: bind!("napi_get_cb_info"),
        create_reference: bind!("napi_create_reference"),
        get_reference_value: bind!("napi_get_reference_value"),
        create_threadsafe_function: bind!("napi_create_threadsafe_function"),
        call_threadsafe_function: bind!("napi_call_threadsafe_function"),
    })
}

/// `napi_get_all_property_names`：连原型上的 getter 一起列出来。
pub type AllNames = unsafe extern "system" fn(Env, Value, i32, i32, i32, *mut Value) -> Status;
/// `napi_get_and_clear_last_exception`：取属性时 getter 抛了异常，得把现场清干净。
pub type ClearException = unsafe extern "system" fn(Env, *mut Value) -> Status;

/// 可选符号：运行时里没有就返回 `None`，调用方退回老办法。
fn optional<T: Copy>(name: &str) -> Option<T> {
    symbol(name).map(|address| unsafe { std::mem::transmute_copy(&address) })
}

pub fn all_property_names() -> Option<AllNames> {
    static SLOT: OnceLock<Option<AllNames>> = OnceLock::new();
    *SLOT.get_or_init(|| optional("napi_get_all_property_names"))
}

pub fn clear_exception() -> Option<ClearException> {
    static SLOT: OnceLock<Option<ClearException>> = OnceLock::new();
    *SLOT.get_or_init(|| optional("napi_get_and_clear_last_exception"))
}

/// 按名字在宿主的导出表里找 N-API 函数：先 QQNT.dll，再 node.dll，最后主模块。
#[cfg(windows)]
pub fn symbol(name: &str) -> Option<usize> {
    let mut modules: Vec<*mut c_void> = Vec::new();
    for dll in ["QQNT.dll", "node.dll"] {
        let module = unsafe { crate::GetModuleHandleW(crate::wide(dll).as_ptr()) };
        if !module.is_null() {
            modules.push(module);
        }
    }
    // 空句柄表示「主模块」，兜底用
    modules.push(std::ptr::null_mut());

    for module in modules {
        let address =
            unsafe { crate::GetProcAddress(module, crate::narrow(name).as_ptr() as *const c_char) };
        if !address.is_null() {
            return Some(address as usize);
        }
    }
    None
}

/// 按名字在宿主里找 N-API 函数。
///
/// Linux 版客户端把 Node 静态链进了 `qq` 可执行文件，并把这些符号导出到动态
/// 符号表（`nm -D` 能看到整套 `napi_*`），所以 `dlsym(RTLD_DEFAULT)` 直接命中。
#[cfg(unix)]
pub fn symbol(name: &str) -> Option<usize> {
    unsafe extern "C" {
        fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
    }
    // glibc 里 `RTLD_DEFAULT` 就是空句柄
    const RTLD_DEFAULT: *mut c_void = std::ptr::null_mut();

    let key = std::ffi::CString::new(name).ok()?;
    let address = unsafe { dlsym(RTLD_DEFAULT, key.as_ptr()) };
    (!address.is_null()).then_some(address as usize)
}
