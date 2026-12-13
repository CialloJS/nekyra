//! 客户端对象与 JSON 的互转。
//!
//! 桥的两端一边是 N-API 的 `napi_value`，一边是宿主给的 JSON。这层负责把
//! 客户端的返回值摊平成 JSON（bigint 转字符串、函数与 undefined 丢掉），
//! 以及把 JSON 还原成客户端能接受的参数（`{"$map":{...}}` 还原成 `new Map()`，
//! `{"$bytes":[...]}` 还原成 `Uint8Array`、`{"$buffer":[...]}` 还原成 `Buffer`）。

use std::ffi::CString;

use serde_json::{Map, Number, Value as Json};

use crate::napi::{
    self, Env, T_BIGINT, T_BOOLEAN, T_FUNCTION, T_NULL, T_NUMBER, T_STRING, T_SYMBOL, T_UNDEFINED,
    Value,
};

/// 展开深度上限：客户端对象层层嵌套且带循环引用，到这就停。
const MAX_DEPTH: u8 = 8;

/// `napi_get_all_property_names` 的三个枚举：连原型一起、全都要、数字键转字符串。
const KEY_INCLUDE_PROTOTYPES: i32 = 0;
const KEY_ALL: i32 = 0;
const KEY_NUMBERS_TO_STRINGS: i32 = 1;

/// `napi_value` → JSON。
pub fn read(env: Env, value: Value) -> Json {
    let json = read_at(env, value, 0);
    // 客户端的 getter 读一个抛一个，残留的异常会让后面所有调用直接失败，收尾清干净
    tidy(env);
    json
}

/// 清掉挂起的异常。`napi_*` 一旦看到它，后面每个调用都只回 10。
pub fn tidy(env: Env) {
    let Some(clear) = napi::clear_exception() else {
        return;
    };
    let mut ignored: Value = std::ptr::null_mut();
    unsafe { clear(env, &mut ignored) };
}

fn read_at(env: Env, value: Value, depth: u8) -> Json {
    let Some(api) = napi::api() else {
        return Json::Null;
    };
    if value.is_null() {
        return Json::Null;
    }
    let mut kind = T_UNDEFINED;
    if unsafe { (api.typeof_value)(env, value, &mut kind) } != napi::OK {
        return Json::Null;
    }

    match kind {
        T_UNDEFINED | T_NULL | T_SYMBOL => Json::Null,
        T_BOOLEAN => {
            let mut flag = false;
            if unsafe { (api.get_value_bool)(env, value, &mut flag) } == napi::OK {
                Json::Bool(flag)
            } else {
                Json::Null
            }
        }
        T_NUMBER => {
            let mut number = 0.0;
            if unsafe { (api.get_value_double)(env, value, &mut number) } != napi::OK {
                return Json::Null;
            }
            number_to_json(number)
        }
        // bigint 超出 JSON 的表示范围，转成字符串交给上层自己解析
        T_BIGINT => {
            let mut raw = 0i64;
            let mut lossless = false;
            if unsafe { (api.get_value_bigint_int64)(env, value, &mut raw, &mut lossless) }
                == napi::OK
            {
                Json::String(raw.to_string())
            } else {
                Json::Null
            }
        }
        T_STRING => Json::String(read_string(env, value)),
        T_FUNCTION => Json::Null,
        _ if depth >= MAX_DEPTH => Json::Null,
        _ => read_object(env, value, depth),
    }
}

fn read_string(env: Env, value: Value) -> String {
    let Some(api) = napi::api() else {
        return String::new();
    };
    let mut len = 0usize;
    if unsafe { (api.get_value_string_utf8)(env, value, std::ptr::null_mut(), 0, &mut len) }
        != napi::OK
    {
        return String::new();
    }
    let mut buffer = vec![0u8; len + 1];
    if unsafe {
        (api.get_value_string_utf8)(
            env,
            value,
            buffer.as_mut_ptr() as *mut _,
            buffer.len(),
            &mut len,
        )
    } != napi::OK
    {
        return String::new();
    }
    buffer.truncate(len);
    String::from_utf8_lossy(&buffer).into_owned()
}

fn read_object(env: Env, value: Value, depth: u8) -> Json {
    let Some(api) = napi::api() else {
        return Json::Null;
    };

    let mut is_array = false;
    let _ = unsafe { (api.is_array)(env, value, &mut is_array) };
    if is_array {
        let mut len = 0u32;
        if unsafe { (api.get_array_length)(env, value, &mut len) } != napi::OK {
            return Json::Array(Vec::new());
        }
        let mut items = Vec::with_capacity(len as usize);
        for index in 0..len {
            let mut item: Value = std::ptr::null_mut();
            if unsafe { (api.get_element)(env, value, index, &mut item) } == napi::OK {
                items.push(read_at(env, item, depth + 1));
            }
        }
        return Json::Array(items);
    }

    let mut names: Value = std::ptr::null_mut();
    if unsafe { (api.get_property_names)(env, value, &mut names) } != napi::OK {
        return Json::Null;
    }
    let mut len = 0u32;
    if unsafe { (api.get_array_length)(env, names, &mut len) } != napi::OK {
        return Json::Null;
    }
    if len == 0 {
        // 自有属性一个都没有：要么是 Map（成员资料就是 uid→信息 这么装的），
        // 要么字段全挂在原型 getter 上。两种都试着摊开，实在没有才当空对象
        if let Some(entries) = from_entries(env, value, depth) {
            return entries;
        }
        return prototype_fields(env, value, depth);
    }

    let mut out = Map::new();
    for index in 0..len {
        let mut key: Value = std::ptr::null_mut();
        if unsafe { (api.get_element)(env, names, index, &mut key) } != napi::OK {
            continue;
        }
        let name = read_string(env, key);
        let Ok(cname) = CString::new(name.clone()) else {
            continue;
        };
        let mut item: Value = std::ptr::null_mut();
        if unsafe { (api.get_named_property)(env, value, cname.as_ptr(), &mut item) } != napi::OK {
            continue;
        }
        // 函数与 undefined 在 JSON 里没有对应物，直接丢掉
        let mut kind = T_UNDEFINED;
        let _ = unsafe { (api.typeof_value)(env, item, &mut kind) };
        if kind == T_FUNCTION || kind == T_UNDEFINED {
            continue;
        }
        out.insert(name, read_at(env, item, depth + 1));
    }
    Json::Object(out)
}

/// `Array.from(value)`：Map / Set 摊成数组，摊不出来（普通对象）返回 `None`。
fn from_entries(env: Env, value: Value, depth: u8) -> Option<Json> {
    let api = napi::api()?;
    let array = named(env, global(env)?, "Array")?;
    let from = named(env, array, "from")?;
    if kind(env, from) != T_FUNCTION {
        return None;
    }
    let mut out: Value = std::ptr::null_mut();
    let argv = [value];
    if unsafe { (api.call_function)(env, undefined(env), from, 1, argv.as_ptr(), &mut out) }
        != napi::OK
    {
        return None;
    }
    let mut len = 0u32;
    let _ = unsafe { (api.get_array_length)(env, out, &mut len) };
    if len == 0 {
        return None;
    }
    Some(read_at(env, out, depth + 1))
}

/// 把原型链上的字段也读出来：客户端的成员资料、服务对象都是 getter 挂原型。
fn prototype_fields(env: Env, value: Value, depth: u8) -> Json {
    let empty = Json::Object(Map::new());
    let (Some(api), Some(all)) = (napi::api(), napi::all_property_names()) else {
        return empty;
    };
    let mut names: Value = std::ptr::null_mut();
    if unsafe {
        all(
            env,
            value,
            KEY_INCLUDE_PROTOTYPES,
            KEY_ALL,
            KEY_NUMBERS_TO_STRINGS,
            &mut names,
        )
    } != napi::OK
    {
        return empty;
    }
    let mut len = 0u32;
    if unsafe { (api.get_array_length)(env, names, &mut len) } != napi::OK {
        return empty;
    }

    let mut out = Map::new();
    for index in 0..len {
        let mut key: Value = std::ptr::null_mut();
        if unsafe { (api.get_element)(env, names, index, &mut key) } != napi::OK {
            continue;
        }
        let name = read_string(env, key);
        // 原型链会带出 Object.prototype 那一套和 __proto__：跳过，免得绕回自己
        if name.starts_with("__") || name == "constructor" {
            continue;
        }
        let Ok(cname) = CString::new(name.clone()) else {
            continue;
        };
        let mut item: Value = std::ptr::null_mut();
        if unsafe { (api.get_named_property)(env, value, cname.as_ptr(), &mut item) } != napi::OK {
            // getter 抛异常会把环境弄脏，清掉再往下走
            if let Some(clear) = napi::clear_exception() {
                let mut ignored: Value = std::ptr::null_mut();
                unsafe { clear(env, &mut ignored) };
            }
            continue;
        }
        let kind = kind(env, item);
        if kind == T_FUNCTION || kind == T_UNDEFINED {
            continue;
        }
        out.insert(name, read_at(env, item, depth + 1));
    }
    Json::Object(out)
}

/// 对象上所有能拿到的名字（含原型链），只列名字、不读值。
///
/// 「这个服务对象到底有哪些方法」只能靠它回答：方法在 `read` 里会被丢掉，
/// 名字本身才是唯一能试出正确入口的线索。原型上的 getter 不碰，所以不会
/// 因为某个字段读不出来把环境弄脏。
pub fn names(env: Env, value: Value) -> Vec<String> {
    let Some(api) = napi::api() else {
        return Vec::new();
    };
    let mut list: Value = std::ptr::null_mut();
    let status = match napi::all_property_names() {
        Some(all) => unsafe {
            all(
                env,
                value,
                KEY_INCLUDE_PROTOTYPES,
                KEY_ALL,
                KEY_NUMBERS_TO_STRINGS,
                &mut list,
            )
        },
        None => unsafe { (api.get_property_names)(env, value, &mut list) },
    };
    if status != napi::OK {
        return Vec::new();
    }
    let mut len = 0u32;
    if unsafe { (api.get_array_length)(env, list, &mut len) } != napi::OK {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(len as usize);
    for index in 0..len {
        let mut key: Value = std::ptr::null_mut();
        if unsafe { (api.get_element)(env, list, index, &mut key) } != napi::OK {
            continue;
        }
        let name = read_string(env, key);
        // 原型链会带出 Object.prototype 那一套：跳过，免得绕回自己
        if name.starts_with("__") || name == "constructor" {
            continue;
        }
        out.push(name);
    }
    out
}

fn number_to_json(number: f64) -> Json {
    if !number.is_finite() {
        return Json::Null;
    }
    if number.fract() == 0.0 && number.abs() < 9.0e15 {
        return Json::Number(Number::from(number as i64));
    }
    Number::from_f64(number)
        .map(Json::Number)
        .unwrap_or(Json::Null)
}

/// JSON → `napi_value`。构造失败带上原因，好定位是哪个参数不对。
pub fn write(env: Env, json: &Json) -> Result<Value, String> {
    let api = napi::api().ok_or("N-API 未就绪")?;
    match json {
        Json::Null => Ok(undefined(env)),
        Json::Bool(flag) => {
            let mut out = std::ptr::null_mut();
            if unsafe { (api.get_boolean)(env, *flag, &mut out) } != napi::OK {
                return Err("布尔值造不出来".into());
            }
            Ok(out)
        }
        Json::Number(number) => {
            let mut out = std::ptr::null_mut();
            let status = match number.as_i64() {
                Some(raw) => unsafe { (api.create_int64)(env, raw, &mut out) },
                None => unsafe {
                    (api.create_double)(env, number.as_f64().unwrap_or(0.0), &mut out)
                },
            };
            if status != napi::OK {
                return Err(format!("数字 {number} 造不出来: {status}"));
            }
            Ok(out)
        }
        Json::String(text) => string(env, text).ok_or_else(|| format!("字符串造不出来: {text}")),
        Json::Array(items) => {
            let mut out = std::ptr::null_mut();
            if unsafe { (api.create_array_with_length)(env, items.len(), &mut out) } != napi::OK {
                return Err("数组造不出来".into());
            }
            for (index, item) in items.iter().enumerate() {
                let value = write(env, item).map_err(|error| format!("第 {index} 项 {error}"))?;
                unsafe { (api.set_element)(env, out, index as u32, value) };
            }
            Ok(out)
        }
        Json::Object(map) => {
            // `{"$map": {...}}` 是「这个位置要 Map 不是对象」的标记
            if let Some(Json::Object(entries)) = map.get("$map") {
                return new_map(env, entries);
            }
            // `{"$bytes": [0..255]}` 是「这个位置要二进制不是数组」的标记：
            // 客户端的发包接口收的是 Buffer/Uint8Array，纯数组会被当成参数类型不对
            if let Some(Json::Array(items)) = map.get("$bytes") {
                return new_bytes(env, items);
            }
            // `{"$buffer": [0..255]}`：要的是 Node 的 Buffer。内核发包接口按
            // `napi_is_buffer` 判类型，普通 `Uint8Array` 过不了这一关，表现是
            // 「包发出去了，但服务端收到的是空内容」
            if let Some(Json::Array(items)) = map.get("$buffer") {
                return new_buffer(env, items);
            }
            let mut out = std::ptr::null_mut();
            if unsafe { (api.create_object)(env, &mut out) } != napi::OK {
                return Err("对象造不出来".into());
            }
            for (key, item) in map {
                let Ok(name) = CString::new(key.clone()) else {
                    continue;
                };
                let value = write(env, item).map_err(|error| format!("字段 {key} {error}"))?;
                unsafe { (api.set_named_property)(env, out, name.as_ptr(), value) };
            }
            Ok(out)
        }
    }
}

fn new_map(env: Env, entries: &Map<String, Json>) -> Result<Value, String> {
    let api = napi::api().ok_or("N-API 未就绪")?;
    let global = global(env).ok_or("取不到全局对象")?;
    let ctor = named(env, global, "Map").ok_or("全局对象上没有 Map")?;

    // Map 是构造器，必须走 `new`：直接调用会抛「Constructor Map requires 'new'」
    let mut map: Value = std::ptr::null_mut();
    let status = unsafe { (api.new_instance)(env, ctor, 0, std::ptr::null(), &mut map) };
    if status != napi::OK {
        return Err(format!("造 Map 失败: {status}"));
    }
    let set = named(env, map, "set").ok_or("Map 上没有 set")?;
    for (key, item) in entries {
        let name = string(env, key).ok_or_else(|| format!("Map 键 {key} 造不出来"))?;
        let value = write(env, item).map_err(|error| format!("Map 值 {key} {error}"))?;
        let argv = [name, value];
        let mut ignored: Value = std::ptr::null_mut();
        let status = unsafe { (api.call_function)(env, map, set, 2, argv.as_ptr(), &mut ignored) };
        if status != napi::OK {
            return Err(format!("Map 写 {key} 失败: {status}"));
        }
    }
    Ok(map)
}

/// 造一个 `Uint8Array`：客户端的发包接口只认二进制，传数组会报参数类型不对。
fn new_bytes(env: Env, items: &[Json]) -> Result<Value, String> {
    let api = napi::api().ok_or("N-API 未就绪")?;
    let global = global(env).ok_or("取不到全局对象")?;
    let ctor = named(env, global, "Uint8Array").ok_or("全局对象上没有 Uint8Array")?;
    // 先把字节摊成普通数组，再交给构造器；`new Uint8Array([..])` 会逐个截成 0..255
    let source = write(env, &Json::Array(items.to_vec()))?;
    let mut out: Value = std::ptr::null_mut();
    let argv = [source];
    let status = unsafe { (api.new_instance)(env, ctor, 1, argv.as_ptr(), &mut out) };
    if status != napi::OK {
        return Err(format!("造二进制失败: {status}"));
    }
    Ok(out)
}

/// 造一个真正的 `Buffer`。
///
/// 内核的发包接口（`sendSsoCmdReqByContend` 之类）用 `napi_is_buffer` 判参数类型，
/// 只给 `Uint8Array` 时它拿不到字节，于是「请求发成功了但服务端收到空包」。
/// `Buffer.from(Uint8Array)` 会复制一份字节，正好能用。
fn new_buffer(env: Env, items: &[Json]) -> Result<Value, String> {
    let api = napi::api().ok_or("N-API 未就绪")?;
    let global = global(env).ok_or("取不到全局对象")?;
    let ctor = named(env, global, "Buffer").ok_or("全局对象上没有 Buffer")?;
    let from = named(env, ctor, "from").ok_or("Buffer 上没有 from")?;
    let source = new_bytes(env, items)?;
    let mut out: Value = std::ptr::null_mut();
    let argv = [source];
    let status = unsafe { (api.call_function)(env, ctor, from, 1, argv.as_ptr(), &mut out) };
    if status != napi::OK {
        return Err(format!("造 Buffer 失败: {status}"));
    }
    Ok(out)
}

/// 全局对象。客户端里找模块、找 `Map` 都要从这里起步。
pub fn global(env: Env) -> Option<Value> {
    let api = napi::api()?;
    let mut out: Value = std::ptr::null_mut();
    if unsafe { (api.get_global)(env, &mut out) } != napi::OK {
        return None;
    }
    Some(out)
}

pub fn undefined(env: Env) -> Value {
    let Some(api) = napi::api() else {
        return std::ptr::null_mut();
    };
    let mut out: Value = std::ptr::null_mut();
    unsafe { (api.get_undefined)(env, &mut out) };
    out
}

pub fn string(env: Env, text: &str) -> Option<Value> {
    let api = napi::api()?;
    let mut out: Value = std::ptr::null_mut();
    if unsafe { (api.create_string_utf8)(env, text.as_ptr() as *const _, text.len(), &mut out) }
        != napi::OK
    {
        return None;
    }
    Some(out)
}

/// 取具名属性，属性不存在时得到 `undefined`。
pub fn named(env: Env, object: Value, key: &str) -> Option<Value> {
    let api = napi::api()?;
    let name = CString::new(key).ok()?;
    let mut out: Value = std::ptr::null_mut();
    if unsafe { (api.get_named_property)(env, object, name.as_ptr(), &mut out) } != napi::OK {
        return None;
    }
    Some(out)
}

/// 取具名属性，失败时把 N-API 状态与客户端抛的异常一并带回来。
///
/// `named` 把「没有这个属性」和「读它的时候客户端抛了」都折成 `None`，排查入口名
/// 对不对时看不出区别 —— 客户端有些入口偏偏就是读的时候抛（挂在访问器上，或者被
/// 一个会抛的 getter 挡着），这种只有把状态与异常消息摊出来才分得清。
pub fn named_checked(env: Env, object: Value, key: &str) -> Result<Value, String> {
    let api = napi::api().ok_or("N-API 未就绪")?;
    let name = CString::new(key).map_err(|error| error.to_string())?;
    let mut out: Value = std::ptr::null_mut();
    let status = unsafe { (api.get_named_property)(env, object, name.as_ptr(), &mut out) };
    if status != napi::OK {
        let detail = exception_message(env);
        return Err(match detail.is_empty() {
            true => format!("读不了（状态 {status}）"),
            false => format!("读不了（状态 {status}）：{detail}"),
        });
    }
    Ok(out)
}

/// 取具名属性，直接读不到就退回属性描述符再试一次。
///
/// 客户端有些入口直接读会失败（实测 `NodeIQQNTWrapperSession.getNTWrapperSession`
/// 就是这样：名字列得出来，读却抛），但描述符里的 `value` / `get` 照样能用。
/// 所以按「正常读 → 描述符里的值 → 带着原对象当 this 调 getter」三步试。
pub fn named_any(env: Env, object: Value, key: &str) -> Option<Value> {
    if let Some(found) = named(env, object, key) {
        let kind = kind(env, found);
        if kind != T_UNDEFINED && kind != T_NULL {
            return Some(found);
        }
    }
    // 读失败可能留下挂起的异常，先清干净，后面的调用才不会被连累
    tidy(env);
    let descriptor = descriptor(env, object, key)?;
    if let Some(found) = named(env, descriptor, "value") {
        if kind(env, found) != T_UNDEFINED {
            return Some(found);
        }
    }
    let getter = named(env, descriptor, "get")?;
    if kind(env, getter) != T_FUNCTION {
        return None;
    }
    // 访问器必须带着原对象当 this 调：里面的状态全在它身上
    let api = napi::api()?;
    let mut out: Value = std::ptr::null_mut();
    let argv: [Value; 0] = [];
    if unsafe { (api.call_function)(env, object, getter, 0, argv.as_ptr(), &mut out) } != napi::OK {
        tidy(env);
        return None;
    }
    Some(out)
}

/// `Object.getOwnPropertyDescriptor(对象, 名字)`：这个属性到底是数据还是访问器。
///
/// 直接读不出来时，它是唯一能说明「为什么读不出来」的东西。拿不到回 `None`。
pub fn descriptor(env: Env, object: Value, key: &str) -> Option<Value> {
    let api = napi::api()?;
    let ctor = named(env, global(env)?, "Object")?;
    let method = named(env, ctor, "getOwnPropertyDescriptor")?;
    if kind(env, method) != T_FUNCTION {
        return None;
    }
    let name = string(env, key)?;
    let mut out: Value = std::ptr::null_mut();
    let argv = [object, name];
    if unsafe { (api.call_function)(env, ctor, method, 2, argv.as_ptr(), &mut out) } != napi::OK {
        tidy(env);
        return None;
    }
    Some(out)
}

/// 取出挂起的异常，只留它的 `message`。
fn exception_message(env: Env) -> String {
    let Some(clear) = napi::clear_exception() else {
        return String::new();
    };
    let mut thrown: Value = std::ptr::null_mut();
    if unsafe { clear(env, &mut thrown) } != napi::OK || thrown.is_null() {
        return String::new();
    }
    let Some(message) = named(env, thrown, "message") else {
        return String::new();
    };
    if kind(env, message) != T_STRING {
        return String::new();
    }
    read_string(env, message)
}

/// 当前值的类型。
pub fn kind(env: Env, value: Value) -> i32 {
    let Some(api) = napi::api() else {
        return T_UNDEFINED;
    };
    let mut out = T_UNDEFINED;
    let _ = unsafe { (api.typeof_value)(env, value, &mut out) };
    out
}
