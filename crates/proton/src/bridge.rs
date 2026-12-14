//! 桥本体：在客户端主进程里跑一条回环连接，把宿主的请求翻译成原生调用。
//!
//! 全程不执行任何脚本：
//!
//!   * 读线程跑在普通 OS 线程上，负责连宿主、收请求、写应答；
//!   * 请求要动客户端对象，而 N-API 只允许在 Node 主线程调用，所以通过
//!     `napi_create_threadsafe_function` 把请求投递回主线程，结果再用管道回传；
//!   * 监听回调是我们在主线程上造的 JS 函数，客户端一调就把数据推回宿主。
//!
//! 客户端结构（从哪个模块取会话、类叫什么）全在 `boot.json` 里，由宿主生成。

use std::collections::HashMap;
use std::ffi::{CString, c_void};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::Duration;

use serde_json::{Value as Json, json};

use crate::napi::{
    self, CallInfo, Env, Ref, T_FUNCTION, T_NULL, T_OBJECT, T_UNDEFINED, Tsfn, Value,
};
#[cfg(windows)]
use crate::silence;
use crate::value;

/// 宿主给的应答里，请求与应答靠它对齐。
type Reply = mpsc::Sender<Json>;

/// 一次回调最多接几个参数：客户端的监听回调最多也就两三段。
const MAX_ARGS: usize = 8;

/// 主线程要处理的一件事：一个请求 + 一条回话的路。
struct Task {
    request: Json,
    reply: Reply,
}

/// 一次调用走到一半的进度：还剩哪些路径没走、最后一段的参数、回话对哪个请求。
#[derive(Clone)]
struct Pending {
    id: Json,
    rest: Vec<String>,
    args: Json,
}

/// 一次挂起调用的续体。兑现与拒绝只会来一个，所以进度放在共享格子里取走即空。
struct Resume {
    ok: bool,
    shared: Arc<Mutex<Option<Pending>>>,
}

/// 待发往宿主的字节流（应答与事件都走这里，保证只有一个线程写 socket）。
static OUTBOX: OnceLock<Mutex<Option<mpsc::Sender<Vec<u8>>>>> = OnceLock::new();
/// 当前连接：写线程从这里取，读线程重连时替换。
static LINK: OnceLock<Mutex<Option<TcpStream>>> = OnceLock::new();
/// 桥配置。
static BOOT: OnceLock<Boot> = OnceLock::new();

/// `boot.json` 的形状。
#[derive(Clone)]
struct Boot {
    host: String,
    port: u16,
    /// 客户端 app 目录：`wrapper.node` 就在这下面
    dir: PathBuf,
    log: PathBuf,
    /// 是否把客户端窗口全部藏起来（只在 Windows 上有意义）
    #[cfg_attr(not(windows), allow(dead_code))]
    silent: bool,
    /// 我们自己那个实例的数据目录；命令行里带它的进程才算自己人
    instance: String,
    roots: HashMap<String, Root>,
}

#[derive(Clone)]
struct Root {
    module: String,
    factory: String,
    attempts: Vec<Attempt>,
    /// 这个根有好几个候选实例、只有一个能用（会话就是这样），要试出活的再落位
    pick: bool,
    /// 这个根直接用模块导出的类本身：方法挂在类的静态上、没有实例可取（工具类就是这样）
    direct: bool,
}

#[derive(Clone)]
struct Attempt {
    call: String,
    args: Json,
}

fn outbox() -> &'static Mutex<Option<mpsc::Sender<Vec<u8>>>> {
    OUTBOX.get_or_init(|| Mutex::new(None))
}

fn link() -> &'static Mutex<Option<TcpStream>> {
    LINK.get_or_init(|| Mutex::new(None))
}

/// 桥入口：模块被客户端 `require` 时调用一次。
pub fn start(env: Env) {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    let Some(boot) = load_boot() else { return };
    // 用户自己也开着 QQ，加载的是同一个代理模块。不设这道门，他的实例也会连上来
    // 抢通道，还会被我们一起静默掉 —— 只认命令行里带我们数据目录的那个。
    if !ours(&boot) {
        log(
            &boot,
            &format!("不是我们拉起的实例（pid {}），不接管", std::process::id()),
        );
        return;
    }
    if napi::api().is_none() {
        log(
            &boot,
            &format!(
                "N-API 加载失败，缺 {}",
                napi::missing().unwrap_or_else(|| "未知符号".into())
            ),
        );
        return;
    }
    let tsfn = match create_tsfn(env) {
        Ok(tsfn) => tsfn,
        Err(error) => {
            log(&boot, &format!("建不了主线程投递口：{error}"));
            return;
        }
    };
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    *outbox().lock().unwrap() = Some(tx);

    // 静默要赶在客户端建窗之前，所以放在连宿主之前做。Linux 没有窗口要藏，
    // 留着窗口也不碍事，就不做这一步
    #[cfg(windows)]
    if boot.silent {
        match silence::apply(env) {
            Ok(detail) => log(&boot, &format!("已静默：{detail}")),
            Err(error) => log(&boot, &format!("静默失败：{error}")),
        }
        silence::guard();
    }
    log(
        &boot,
        &format!("桥已启动，开始连宿主（pid {}）", std::process::id()),
    );

    let address = format!("{}:{}", boot.host, boot.port);
    let handle = tsfn as usize;
    let watcher = boot.clone();
    std::thread::spawn(move || writer_loop(rx));
    std::thread::spawn(move || reader_loop(handle, address, watcher));
}

// ---------------------------------------------------------------- 线程两侧

fn writer_loop(rx: mpsc::Receiver<Vec<u8>>) {
    while let Ok(bytes) = rx.recv() {
        let mut guard = link().lock().unwrap();
        if let Some(stream) = guard.as_mut() {
            let _ = stream.write_all(&bytes);
            let _ = stream.flush();
        }
    }
}

fn reader_loop(tsfn: usize, address: String, boot: Boot) {
    // 断开只记一次：宿主重启时这里会反复重连，每拍都写会把 boot.log 刷满
    let mut announced = false;
    loop {
        if let Ok(stream) = TcpStream::connect(&address) {
            let _ = stream.set_nodelay(true);
            if let Ok(clone) = stream.try_clone() {
                *link().lock().unwrap() = Some(clone);
            }
            log(&boot, "已连上宿主");
            announced = false;
            push(json!({ "kind": "hello", "pid": std::process::id() }));

            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        let text = line.trim();
                        if text.is_empty() {
                            continue;
                        }
                        let Ok(request) = serde_json::from_str::<Json>(text) else {
                            continue;
                        };
                        push(answer(&request, run(tsfn, &request)));
                    }
                }
            }
        }
        *link().lock().unwrap() = None;
        if !announced {
            log(&boot, "与宿主断开，1 秒后重连");
            announced = true;
        }
        // 重连间隔要短：宿主重启后是靠「桥自己连回来」判断客户端还活着的，
        // 间隔越长，宿主就得等越久才能确认「别拉新的」。
        std::thread::sleep(Duration::from_secs(1));
    }
}

/// 把请求投递回主线程执行，并等它给出结果。
fn run(tsfn: usize, request: &Json) -> Json {
    let (tx, rx) = mpsc::channel();
    let task = Box::new(Task {
        request: request.clone(),
        reply: tx,
    });
    let Some(api) = napi::api() else {
        return json!({ "ok": false, "error": "N-API 未就绪" });
    };
    let status = unsafe {
        (api.call_threadsafe_function)(
            tsfn as Tsfn,
            Box::into_raw(task) as *mut c_void,
            napi::TSFN_BLOCKING,
        )
    };
    if status != napi::OK {
        return json!({ "ok": false, "error": format!("投递主线程失败: {status}") });
    }
    rx.recv()
        .unwrap_or_else(|_| json!({ "ok": false, "error": "主线程无应答" }))
}

/// 把结果套上请求 id。
fn answer(request: &Json, reply: Json) -> Json {
    let id = request.get("id").cloned().unwrap_or(Json::Null);
    match reply {
        Json::Object(map) => {
            let mut out = map;
            out.insert("id".into(), id);
            Json::Object(out)
        }
        other => json!({ "id": id, "ok": false, "error": other.to_string() }),
    }
}

/// 写一条给宿主（应答或事件）。
fn push(message: Json) {
    let Ok(mut bytes) = serde_json::to_vec(&message) else {
        return;
    };
    bytes.push(b'\n');
    if let Some(tx) = outbox().lock().unwrap().as_ref() {
        let _ = tx.send(bytes);
    }
}

// ------------------------------------------------------------ 主线程一侧

/// 主线程执行：请求进来，结果回去。
unsafe extern "system" fn on_task(
    env: Env,
    _callback: Value,
    _context: *mut c_void,
    data: *mut c_void,
) {
    if data.is_null() {
        return;
    }
    let task = unsafe { Box::from_raw(data as *mut Task) };
    let reply = handle(env, &task.request);
    let _ = task.reply.send(reply);
}

fn handle(env: Env, request: &Json) -> Json {
    let action = request
        .get("action")
        .and_then(Json::as_str)
        .unwrap_or_default();
    let args = request.get("args").cloned().unwrap_or(Json::Null);
    let id = request.get("id").cloned().unwrap_or(Json::Null);
    let result = match action {
        "ping" => Ok(json!({ "pong": true })),
        "call" => call(env, &args, &id),
        "listen" => listen(env, &args),
        "fetch" => fetch(env, &args, &id),
        // 诊断用：只列名字，不调用也不读值
        "keys" => keys(env, &args),
        "exports" => exports(env, &args),
        "members" => members(env, &args),
        // 量本地图片宽高：走客户端自己的解码器，不手写文件头解析
        "image" => image_size(env, &args),
        // 诊断用：逐个名字试读，把「读到了什么 / 为什么读不到」摊出来
        "props" => props(env, &args),
        "sessions" => sessions(env, &args),
        // 会话换了就重新挑：宿主取不到会话列表时调
        "repick" => repick(env, &args),
        // 进程内的补丁：装钩子 / 放待替换的字节 / 看状态
        #[cfg(windows)]
        "hook" => crate::hook::command(&args),
        other => Err(format!("未知动作: {other}")),
    };
    match result {
        Ok(data) => json!({ "ok": true, "data": data }),
        Err(error) => json!({ "ok": false, "error": error }),
    }
}

/// `call`：按路径落位后取最后一个名字——是方法就带参调用，是属性就直接读。
///
/// 客户端那些对象（会话状态、登录列表条目）的字段大多挂在原型上，是 getter：
/// 枚举属性看不到，只能按名字取。所以这里不能只认方法。
fn call(env: Env, args: &Json, id: &Json) -> Result<Json, String> {
    let name = args.get("root").and_then(Json::as_str).unwrap_or("session");
    let root = root_value(env, name)?;
    let state = Pending {
        id: id.clone(),
        rest: strings(args.get("path")),
        args: args.get("args").cloned().unwrap_or(Json::Null),
    };
    walk(env, root, state)
}

/// 沿路径往下走：中途的函数一律零参调用（服务都是这么拿的），最后一段吃参数。
///
/// 名字带 `()` 的那一段也吃参数，好让调用之后还能继续往下读字段。
/// 碰到 Promise 就挂回调等它兑现，兑现后从断点接着走——客户端一大半接口是
/// 异步的，同步读只能拿到空对象。
fn walk(env: Env, start: Value, state: Pending) -> Result<Json, String> {
    let mut current = start;
    let mut rest = state.rest.as_slice();
    while let Some((segment, tail)) = rest.split_first() {
        let (key, takes_args) = match segment.strip_suffix("()") {
            Some(name) => (name, true),
            None => (segment.as_str(), tail.is_empty()),
        };
        let next =
            value::named_any(env, current, key).ok_or_else(|| format!("客户端没有 {key}"))?;
        let kind = value::kind(env, next);
        if kind == T_UNDEFINED || kind == T_NULL {
            return Err(format!("{key} 是空的"));
        }
        let produced = if kind == T_FUNCTION {
            // 参数里可能留了回调位：数据从回调回来，调用本身只回「已受理」
            let waiting = takes_args && wants_callback(&state.args);
            let callback = if waiting {
                Some(wait_callback(env, &state.id)?)
            } else {
                None
            };
            let argv = if takes_args {
                arguments(env, Some(&state.args), callback)?
            } else {
                Vec::new()
            };
            let produced =
                invoke(env, current, next, &argv).map_err(|error| format!("{key} {error}"))?;
            if waiting {
                return Ok(json!({ "$pending": true }));
            }
            produced
        } else {
            next
        };
        let ahead = Pending {
            id: state.id.clone(),
            rest: tail.to_vec(),
            args: state.args.clone(),
        };
        if let Some(marker) = suspend(env, produced, ahead)? {
            return Ok(marker);
        }
        current = produced;
        rest = tail;
    }
    Ok(value::read(env, current))
}

/// 结果是不是 Promise：是就挂上兑现与拒绝两个回调，先回一个「还在等」的标记。
fn suspend(env: Env, produced: Value, next: Pending) -> Result<Option<Json>, String> {
    if value::kind(env, produced) != T_OBJECT {
        return Ok(None);
    }
    let Some(then) = value::named(env, produced, "then") else {
        return Ok(None);
    };
    if value::kind(env, then) != T_FUNCTION {
        return Ok(None);
    }

    let shared = Arc::new(Mutex::new(Some(next)));
    let fulfilled = resume(env, "ok", true, shared.clone())?;
    let rejected = resume(env, "err", false, shared)?;
    invoke(env, produced, then, &[fulfilled, rejected])?;
    Ok(Some(json!({ "$pending": true })))
}

/// 造一个「兑现后接着走」的回调：`ok` 决定它接的是值还是错误。
fn resume(
    env: Env,
    name: &str,
    ok: bool,
    shared: Arc<Mutex<Option<Pending>>>,
) -> Result<Value, String> {
    let api = napi::api().ok_or("N-API 未就绪")?;
    let key = CString::new(name).map_err(|e| e.to_string())?;
    let data = Box::into_raw(Box::new(Resume { ok, shared })) as *mut c_void;
    let mut callback: Value = std::ptr::null_mut();
    let status = unsafe {
        (api.create_function)(env, key.as_ptr(), 1, Some(on_resume), data, &mut callback)
    };
    if status != napi::OK {
        // 造不出来就把这盒数据收回来，别漏
        unsafe { drop(Box::from_raw(data as *mut Resume)) };
        return Err(format!("造不了回调: {status}"));
    }
    Ok(callback)
}

/// Promise 落定后从断点继续：走完剩下的路径，再把结果推给宿主。
unsafe extern "system" fn on_resume(env: Env, info: CallInfo) -> Value {
    let Some(api) = napi::api() else {
        return value::undefined(env);
    };
    let mut argc = 1usize;
    let mut argv = [std::ptr::null_mut() as Value; 1];
    let mut data: *mut c_void = std::ptr::null_mut();
    unsafe {
        (api.get_cb_info)(
            env,
            info,
            &mut argc,
            argv.as_mut_ptr(),
            std::ptr::null_mut(),
            &mut data,
        )
    };
    if data.is_null() {
        return value::undefined(env);
    }
    let resume = unsafe { Box::from_raw(data as *mut Resume) };
    // 兑现与拒绝只会来一个，后到的那份拿不到进度，直接不理
    let Some(state) = resume.shared.lock().unwrap().take() else {
        return value::undefined(env);
    };
    let settled = if argc > 0 {
        argv[0]
    } else {
        value::undefined(env)
    };
    let id = state.id.clone();

    if !resume.ok {
        let reason = value::read(env, settled);
        push(
            json!({ "kind": "resolve", "id": id, "error": format!("客户端异步调用失败: {reason}") }),
        );
        return value::undefined(env);
    }
    match walk(env, settled, state) {
        // 又碰上一个 Promise：继续等，回话由下一层发
        Ok(next) if next.get("$pending").is_some() => {}
        Ok(next) => push(json!({ "kind": "resolve", "id": id, "data": next })),
        Err(error) => push(json!({ "kind": "resolve", "id": id, "error": error })),
    }
    value::undefined(env)
}

/// 已挂在客户端上的监听器，按「服务 + 挂法」索引。
static LISTENED: OnceLock<Mutex<HashMap<String, Attached>>> = OnceLock::new();

/// 一个监听器句柄。N-API 的值只是主线程上的指针，只在主线程读写。
///
/// `_reference` 是强引用：`napi_value` 出了作用域就不再是 GC 根，不自己攥住的话
/// 监听对象会被回收，客户端再回调就找不到方法了。
struct Attached {
    listener: Value,
    _reference: usize,
}

unsafe impl Send for Attached {}

/// 同一处监听只留一个：挂新的之前先摘掉上一次挂的那个。
///
/// 桥活在客户端进程里，宿主重启后旧 listener 不会自己消失；不摘的话
/// 同一条消息会被推好几遍（重启几次就几遍）。
fn attach(
    env: Env,
    owner: Value,
    add: &str,
    key: String,
    listener: Value,
) -> Result<Value, String> {
    let remove = add.replacen("add", "remove", 1);
    let reference = make_reference(env, listener).ok_or("攥不住监听对象")?;
    if let Some(old) = LISTENED
        .get_or_init(Default::default)
        .lock()
        .unwrap()
        .insert(
            key,
            Attached {
                listener,
                _reference: reference,
            },
        )
    {
        // 摘不掉不影响新监听，忽略即可
        if let Some(method) = value::named_any(env, owner, &remove) {
            let _ = invoke(env, owner, method, &[old.listener]);
        }
    }
    let method = value::named_any(env, owner, add).ok_or_else(|| format!("客户端没有 {add}"))?;
    invoke(env, owner, method, &[listener])
}

/// `listen`：在服务对象上挂监听，回调里出现的每个名字都以事件推回宿主。
fn listen(env: Env, args: &Json) -> Result<Json, String> {
    let name = args.get("root").and_then(Json::as_str).unwrap_or("session");
    let path = strings(args.get("path"));
    let add = args
        .get("attach")
        .and_then(Json::as_str)
        .ok_or("缺少 attach")?;
    let mut events = strings(args.get("events"));

    let owner = resolve(env, root_value(env, name)?, &path)?;
    let listener = object(env)?;

    // 客户端会按名字回取回调；名字没列全就补上常见的那批，免得它拿到 undefined
    for fallback in FALLBACK {
        if !events.iter().any(|event| event == fallback) {
            events.push((*fallback).to_string());
        }
    }
    for event in &events {
        let Ok(key) = CString::new(event.as_str()) else {
            continue;
        };
        let mut callback: Value = std::ptr::null_mut();
        let Some(api) = napi::api() else {
            return Err("N-API 未就绪".into());
        };
        let data = Box::into_raw(Box::new(key.clone())) as *mut c_void;
        let status = unsafe {
            (api.create_function)(
                env,
                key.as_ptr(),
                event.len(),
                Some(on_event),
                data,
                &mut callback,
            )
        };
        if status != napi::OK {
            continue;
        }
        unsafe { (api.set_named_property)(env, listener, key.as_ptr(), callback) };
    }

    let key = format!("{name}/{}", path.join("/"));
    attach(env, owner, add, key, listener)?;
    Ok(json!({ "attached": true }))
}

/// `fetch`：挂监听、调触发方法，把回调里第一次推上来的数据当作本次结果。
///
/// 好友/群列表这类接口都是「调用只回已受理，名单从监听回调推上来」，
/// 光靠 `call` 只能拿到 `{"result":0}`。
fn fetch(env: Env, args: &Json, id: &Json) -> Result<Json, String> {
    let name = args.get("root").and_then(Json::as_str).unwrap_or("session");
    let path = strings(args.get("path"));
    let add = args
        .get("attach")
        .and_then(Json::as_str)
        .ok_or("缺少 attach")?;
    let event = args
        .get("event")
        .and_then(Json::as_str)
        .ok_or("缺少 event")?;
    let trigger = args
        .get("trigger")
        .and_then(Json::as_str)
        .ok_or("缺少 trigger")?;

    let owner = resolve(env, root_value(env, name)?, &path)?;
    let call =
        value::named_any(env, owner, trigger).ok_or_else(|| format!("客户端没有 {trigger}"))?;
    // 监听挂在哪：默认跟触发方法同一个对象。群文件这类事件挂在消息服务的
    // 监听上、触发却在富媒体服务上，所以允许用 `attach_path` 单独指定。
    let attach_path = match args.get("attach_path") {
        Some(given) => strings(Some(given)),
        None => path.clone(),
    };
    let listener_owner = if attach_path == path {
        owner
    } else {
        resolve(env, root_value(env, name)?, &attach_path)?
    };

    let api = napi::api().ok_or("N-API 未就绪")?;
    let key = CString::new(event).map_err(|e| e.to_string())?;
    let listener = object(env)?;
    let data = Box::into_raw(Box::new(Grab {
        id: id.clone(),
        taken: AtomicBool::new(false),
    })) as *mut c_void;
    let mut callback: Value = std::ptr::null_mut();
    if unsafe { (api.create_function)(env, key.as_ptr(), 0, Some(on_grab), data, &mut callback) }
        != napi::OK
    {
        return Err(format!("造不了 {event} 回调"));
    }
    unsafe { (api.set_named_property)(env, listener, key.as_ptr(), callback) };
    attach(
        env,
        listener_owner,
        add,
        format!("{name}/{}/{event}", attach_path.join("/")),
        listener,
    )?;

    let argv = arguments(env, Some(args.get("args").unwrap_or(&Json::Null)), None)?;
    invoke(env, owner, call, &argv)?;
    Ok(json!({ "$pending": true }))
}

/// `repick`：丢掉落位的根，重新挑会话。
///
/// 客户端每登录一次就往后排一个会话，旧的那个上最近会话服务会失效
/// （`msg service is nullptr`）。重新挑一次才能接上新那个。
fn repick(env: Env, args: &Json) -> Result<Json, String> {
    let name = args.get("root").and_then(Json::as_str).unwrap_or("session");
    let boot = BOOT.get().ok_or("桥配置没加载")?;
    let spec = boot
        .roots
        .get(name)
        .ok_or_else(|| format!("未配置的根: {name}"))?;
    forget_roots();
    let module = require(env, &format!("{}/{}", boot.dir.display(), spec.module))?;
    let factory = value::named_any(env, module, &spec.factory)
        .ok_or_else(|| format!("模块里没有 {}", spec.factory))?;
    match pick_session(env, factory, spec) {
        Some(found) => {
            remember(env, name, found);
            Ok(json!({ "picked": true }))
        }
        None => Ok(json!({ "picked": false })),
    }
}

/// `keys`：按路径落位后，只把这个对象上的名字列出来（含原型链）。
///
/// `call` 会调用函数、把函数从 JSON 里丢掉，所以「它到底有哪些方法」只能靠
/// 这个动作问。名字是唯一能试出正确入口的线索。
fn keys(env: Env, args: &Json) -> Result<Json, String> {
    let name = args.get("root").and_then(Json::as_str).unwrap_or("session");
    let path = strings(args.get("path"));
    let owner = resolve(env, root_value(env, name)?, &path)?;
    Ok(json!(value::names(env, owner)))
}

/// `exports`：客户端那个原生模块到底导出了哪些类。
///
/// 有些服务只能从模块的静态入口拿（`NodeIKernelLoginService.get()` 就是这样），
/// 顺着会话往下摸会漏掉它们。名字是唯一的线索，所以只列名字。
fn exports(env: Env, args: &Json) -> Result<Json, String> {
    let name = args.get("root").and_then(Json::as_str).unwrap_or("session");
    let boot = BOOT.get().ok_or("桥配置没加载")?;
    let spec = boot
        .roots
        .get(name)
        .ok_or_else(|| format!("未配置的根: {name}"))?;
    let module = require(env, &format!("{}/{}", boot.dir.display(), spec.module))?;
    Ok(json!(value::names(env, module)))
}

/// `members`：某个原生类上到底有哪些名字（静态的与原型上的都列）。
///
/// 客户端换版本时入口会改名：老版本是 `getNTWrapperSession`，新版本可能换成
/// 别的。只列名字不读值，也不会调用任何东西，用来确认「入口叫什么」。
fn members(env: Env, args: &Json) -> Result<Json, String> {
    let boot = BOOT.get().ok_or("桥配置没加载")?;
    let module_name = args
        .get("module")
        .and_then(Json::as_str)
        .unwrap_or("wrapper.node");
    let factory = args
        .get("factory")
        .and_then(Json::as_str)
        .ok_or("缺少 factory")?;
    let module = require(env, &format!("{}/{}", boot.dir.display(), module_name))?;
    let class =
        value::named_any(env, module, factory).ok_or_else(|| format!("模块里没有 {factory}"))?;
    let own = value::names(env, class);
    let prototype = value::named_any(env, class, "prototype")
        .map(|proto| value::names(env, proto))
        .unwrap_or_default();
    Ok(json!({ "class": own, "prototype": prototype }))
}

/// `image`：量一张本地图片的宽高。
///
/// 不手写文件头解析：客户端本来就要按这张图排版、生成缩略图，它自己的解码器
/// （Electron 的 `nativeImage`）认出来的尺寸才是「客户端眼里的尺寸」。解不开的文件
/// 返回 0×0，调用方按 0 处理。
fn image_size(env: Env, args: &Json) -> Result<Json, String> {
    let path = args.get("path").and_then(Json::as_str).ok_or("缺少 path")?;
    let electron = electron(env)?;
    let native = value::named_any(env, electron, "nativeImage").ok_or("客户端没有 nativeImage")?;
    let create =
        value::named_any(env, native, "createFromPath").ok_or("客户端没有 createFromPath")?;
    let file = value::string(env, path).ok_or("参数不合法")?;
    let image = invoke(env, native, create, &[file])?;
    // 解不开时得到的是一张空图：先问 isEmpty，别把「解不开」当成「图就这么小」
    if let Some(empty) = value::named_any(env, image, "isEmpty") {
        let blank = invoke(env, image, empty, &[])
            .map(|out| value::read(env, out).as_bool().unwrap_or(false))
            .unwrap_or(false);
        if blank {
            return Ok(json!({ "width": 0, "height": 0 }));
        }
    }
    let get_size = value::named_any(env, image, "getSize").ok_or("客户端没有 getSize")?;
    let size = invoke(env, image, get_size, &[])?;
    Ok(json!({
        "width": number(env, size, "width"),
        "height": number(env, size, "height"),
    }))
}

/// Electron 本体：主进程里 `require('electron')` 拿到的那套 API。
fn electron(env: Env) -> Result<Value, String> {
    if let Ok(found) = require(env, "electron") {
        return Ok(found);
    }
    // `createRequire` 按基准目录解析，裸模块名不一定认得；退回入口模块自己的 require
    let global = value::global(env).ok_or("拿不到全局对象")?;
    let process = value::named(env, global, "process").ok_or("拿不到 process")?;
    let main = value::named_any(env, process, "mainModule").ok_or("拿不到 mainModule")?;
    let load = value::named_any(env, main, "require").ok_or("拿不到 require")?;
    let name = value::string(env, "electron").ok_or("参数不合法")?;
    invoke(env, main, load, &[name])
}

/// 读对象上的一个数字字段：没有或不是数字都算 0。
fn number(env: Env, object: Value, key: &str) -> u64 {
    value::named(env, object, key)
        .map(|found| value::read(env, found))
        .and_then(|json| json.as_u64())
        .unwrap_or(0)
}

/// `props`：从模块（或全局对象）起步，按名字落位后逐个试读指定的名字。
///
/// `named` 把「没有这个属性」和「读的时候客户端抛了」都折成 `None`，入口到底叫
/// 什么、为什么读不出来，光看名字列表分不清。这个动作把每个名字的读值状态、
/// 客户端抛的异常、属性描述符（数据属性还是访问器）一起摊出来，还能顺手把落位到
/// 的函数调一次看看回什么。
fn props(env: Env, args: &Json) -> Result<Json, String> {
    let boot = BOOT.get().ok_or("桥配置没加载")?;
    let mut node = if args.get("global").and_then(Json::as_bool).unwrap_or(false) {
        value::global(env).ok_or("拿不到全局对象")?
    } else {
        let module_name = args
            .get("module")
            .and_then(Json::as_str)
            .unwrap_or("wrapper.node");
        require(env, &format!("{}/{}", boot.dir.display(), module_name))?
    };
    let mut parent = node;
    let mut steps: Vec<Json> = Vec::new();

    for key in strings(args.get("path")) {
        match value::named_checked(env, node, &key) {
            Ok(found) => {
                steps.push(json!({ "step": key, "kind": value::kind(env, found) }));
                parent = node;
                node = found;
            }
            Err(error) => {
                steps.push(json!({
                    "step": key,
                    "error": error,
                    "descriptor": describe(env, node, &key),
                }));
                return Ok(json!({ "steps": steps }));
            }
        }
    }

    // 可选：把落位到的这个函数调一次，后面的名字都读它的结果
    if let Some(call_args) = args.get("call") {
        let argv = arguments(env, Some(call_args), None)?;
        match invoke(env, parent, node, &argv) {
            Ok(found) => {
                steps.push(json!({ "call": value::kind(env, found) }));
                node = found;
            }
            Err(error) => {
                steps.push(json!({ "call": error }));
                return Ok(json!({ "steps": steps }));
            }
        }
    }

    let mut rows = Vec::new();
    for key in strings(args.get("names")) {
        match value::named_checked(env, node, &key) {
            Ok(found) => rows.push(json!({ "name": key, "kind": value::kind(env, found) })),
            Err(error) => rows.push(json!({
                "name": key,
                "error": error,
                "descriptor": describe(env, node, &key),
            })),
        }
    }

    // 名字全表：`filter` 给个片段就只看相关的，省得把几百个名字都搬回来
    let filter = args
        .get("filter")
        .and_then(Json::as_str)
        .unwrap_or_default();
    let all: Vec<String> = value::names(env, node)
        .into_iter()
        .filter(|name| name.contains(filter))
        .take(80)
        .collect();
    Ok(json!({ "steps": steps, "names": rows, "all": all }))
}

/// 一个属性的描述符：`value` / `get` / `set` 各自是什么类型。
///
/// 直接读不出来时，它是唯一能说明「为什么读不出来」的东西 —— 数据属性还是访问器，
/// 一看就知道该换哪种读法。
fn describe(env: Env, object: Value, key: &str) -> Json {
    let Some(descriptor) = value::descriptor(env, object, key) else {
        return json!("取不到描述符");
    };
    let kind = value::kind(env, descriptor);
    if kind == T_UNDEFINED || kind == T_NULL {
        return json!("没有这个自有属性");
    }
    let mut out = serde_json::Map::new();
    for field in ["value", "get", "set"] {
        if let Some(found) = value::named(env, descriptor, field) {
            let field_kind = value::kind(env, found);
            if field_kind != T_UNDEFINED {
                out.insert(field.to_string(), json!(field_kind));
            }
        }
    }
    Json::Object(out)
}

/// `sessions`：内核自己认的会话 id，以及每个候选会话上的状态。
///
/// 「取不到会话」有三种完全不同的原因：类上没有入口、入口名字/参数不对，或者
/// 手里这个会话根本不是客户端在用的那个 —— 没初始化过的会话，最近会话服务里
/// 连消息服务都是空的，回执正是 `msg service is nullptr`。一次问清是哪一种：
/// 内核自己报的 id 与配置里的候选 id 全部试一遍，逐个说明拿到的是什么。
///
/// 只认内核自己报出来的 id，绝不凭空造会话：造出来的会话没人初始化，
/// 正好就是上面那个「服务里全是空指针」的状态。
fn sessions(env: Env, _args: &Json) -> Result<Json, String> {
    let boot = BOOT.get().ok_or("桥配置没加载")?;
    let spec = boot.roots.get("session").ok_or("未配置的根: session")?;
    let module = require(env, &format!("{}/{}", boot.dir.display(), spec.module))?;
    let class = value::named_any(env, module, &spec.factory)
        .ok_or_else(|| format!("模块里没有 {}", spec.factory))?;

    let ids = match value::named_any(env, class, "getSessionIdList") {
        Some(method) if value::kind(env, method) == T_FUNCTION => {
            match invoke(env, class, method, &[]) {
                Ok(found) => value::read(env, found),
                Err(error) => json!({ "error": error }),
            }
        }
        Some(_) => json!({ "error": "类上的 getSessionIdList 不是函数" }),
        None => json!({ "error": "类上没有 getSessionIdList" }),
    };

    // 候选：内核报的 id（启动会话包装器上那份）+ 配置里的顺序，两路都试，逐个说明结果
    let mut candidates: Vec<String> = ids
        .as_array()
        .map(|list| {
            list.iter()
                .filter_map(|id| id.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let kernel = match BOOT.get() {
        Some(boot) => kernel_ids(env, boot),
        None => Vec::new(),
    };
    for id in kernel.iter().cloned() {
        if !candidates.contains(&id) {
            candidates.push(id);
        }
    }
    for candidate in &spec.attempts {
        if let Some(Json::String(id)) = candidate.args.get(0) {
            if !candidates.iter().any(|known| known == id) {
                candidates.push(id.clone());
            }
        }
    }

    let mut rows = Vec::new();
    let Some(get) = value::named_any(env, class, "getNTWrapperSession") else {
        return Ok(
            json!({ "ids": ids, "kernel": kernel, "rows": rows, "error": "类上没有 getNTWrapperSession" }),
        );
    };
    if value::kind(env, get) != T_FUNCTION {
        return Ok(
            json!({ "ids": ids, "kernel": kernel, "rows": rows, "error": "类上的 getNTWrapperSession 不是函数" }),
        );
    }
    for id in candidates {
        let Some(arg) = value::string(env, &id) else {
            continue;
        };
        match invoke(env, class, get, &[arg]) {
            Ok(session) => {
                let kind = value::kind(env, session);
                if kind == T_UNDEFINED || kind == T_NULL {
                    rows.push(json!({ "id": id, "error": format!("会话是空的（kind={kind}）") }));
                } else {
                    rows.push(recent_state(env, session, &id));
                }
            }
            Err(error) => rows.push(json!({ "id": id, "error": error })),
        }
    }
    Ok(json!({ "ids": ids, "kernel": kernel, "rows": rows }))
}

/// 一个会话上最近会话服务的状态：服务在不在、回执的 `errCode` / `errMsg`、条数。
fn recent_state(env: Env, session: Value, id: &str) -> Json {
    let mut row = json!({ "id": id, "score": session_score(env, session) });
    let Some(service) = value::named_any(env, session, "getRecentContactService") else {
        row["error"] = json!("会话上没有 getRecentContactService");
        return row;
    };
    let kind = value::kind(env, service);
    if kind == T_UNDEFINED || kind == T_NULL {
        row["error"] = json!("最近会话服务是空的");
        return row;
    }
    let service = if kind == T_FUNCTION {
        match invoke(env, session, service, &[]) {
            Ok(found) => found,
            Err(error) => {
                row["error"] = json!(format!("取最近会话服务失败: {error}"));
                return row;
            }
        }
    } else {
        service
    };
    let Some(sync) = value::named_any(env, service, "getRecentContactListSync") else {
        row["error"] = json!("最近会话服务上没有 getRecentContactListSync");
        return row;
    };
    match invoke(env, service, sync, &[]) {
        Ok(raw) => {
            let raw = value::read(env, raw);
            let count = raw
                .get("sortedContactList")
                .and_then(Json::as_array)
                .map(Vec::len);
            row["errCode"] = raw.get("errCode").cloned().unwrap_or(Json::Null);
            row["errMsg"] = raw.get("errMsg").cloned().unwrap_or(Json::Null);
            row["count"] = count.map(|n| json!(n)).unwrap_or(Json::Null);
        }
        Err(error) => row["error"] = json!(error),
    }
    row
}

/// 等一次回调的收集器。客户端会反复推（列表一有变更就推），只认第一次。
struct Grab {
    id: Json,
    taken: AtomicBool,
}

/// 取数回调：把参数摊成 JSON 推回宿主。
unsafe extern "system" fn on_grab(env: Env, info: CallInfo) -> Value {
    let Some(api) = napi::api() else {
        return value::undefined(env);
    };
    let mut argc = MAX_ARGS;
    let mut argv = [std::ptr::null_mut() as Value; MAX_ARGS];
    let mut data: *mut c_void = std::ptr::null_mut();
    unsafe {
        (api.get_cb_info)(
            env,
            info,
            &mut argc,
            argv.as_mut_ptr(),
            std::ptr::null_mut(),
            &mut data,
        )
    };
    if data.is_null() {
        return value::undefined(env);
    }
    // 这个盒子跟着监听一起活到进程结束，回调可能来很多次，不能收走
    let grab = unsafe { &*(data as *const Grab) };
    if grab.taken.swap(true, Ordering::SeqCst) {
        return value::undefined(env);
    }
    let payload = match argc {
        0 => Json::Null,
        1 => value::read(env, argv[0]),
        many => Json::Array(
            argv[..many]
                .iter()
                .map(|arg| value::read(env, *arg))
                .collect(),
        ),
    };
    push(json!({ "kind": "resolve", "id": grab.id, "data": payload }));
    value::undefined(env)
}

/// 客户端回调名。列全了客户端才不会拿到 `undefined`。
const FALLBACK: &[&str] = &[
    "onRecvMsg",
    "onRecvActiveMsg",
    "onMsgError",
    "onMsgInfoListUpdate",
    "onMsgDelete",
    "onKickoff",
    "onLoginSucceed",
    "onLoginFailed",
    "onQRCodeGetPicture",
    "onUserLogin",
    "onAutoLogin",
    "onLogout",
];

/// 监听回调：客户端一调就推回宿主。
unsafe extern "system" fn on_event(env: Env, info: CallInfo) -> Value {
    let Some(api) = napi::api() else {
        return value::undefined(env);
    };
    // 客户端推回调时参数个数不固定：消息是一条数组，群列表却是「变更类型 + 列表」两段。
    // 全收下来，一个就原样给，多个包成数组，形状交给宿主侧判断。
    let mut argc = MAX_ARGS;
    let mut argv = [std::ptr::null_mut() as Value; MAX_ARGS];
    let mut data: *mut c_void = std::ptr::null_mut();
    unsafe {
        (api.get_cb_info)(
            env,
            info,
            &mut argc,
            argv.as_mut_ptr(),
            std::ptr::null_mut(),
            &mut data,
        )
    };

    let name = if data.is_null() {
        String::new()
    } else {
        unsafe { (*(data as *const CString)).to_string_lossy().into_owned() }
    };
    let payload = match argc {
        0 => Json::Null,
        1 => value::read(env, argv[0]),
        many => Json::Array(
            argv[..many]
                .iter()
                .map(|arg| value::read(env, *arg))
                .collect(),
        ),
    };
    push(json!({ "kind": "event", "name": name, "data": payload }));
    value::undefined(env)
}

/// 一个不做事的主线程函数：投递口的载体、以及封窗用的空操作。
pub(crate) unsafe extern "system" fn noop(env: Env, _info: CallInfo) -> Value {
    value::undefined(env)
}

/// 建主线程投递口。
fn create_tsfn(env: Env) -> Result<Tsfn, String> {
    let api = napi::api().ok_or("N-API 未就绪")?;
    let name = CString::new("nekyra").map_err(|e| e.to_string())?;
    let mut func: Value = std::ptr::null_mut();
    let status = unsafe {
        (api.create_function)(
            env,
            name.as_ptr(),
            6,
            Some(noop),
            std::ptr::null_mut(),
            &mut func,
        )
    };
    if status != napi::OK {
        return Err(format!("create_function 失败: {status}"));
    }
    let resource = value::string(env, "nekyra").ok_or("造不出字符串")?;
    let mut tsfn: Tsfn = std::ptr::null_mut();
    let status = unsafe {
        (api.create_threadsafe_function)(
            env,
            func,
            // 这个位置传空指针才是「没有 async resource」；传 undefined 会被当成
            // 非空值去转对象，直接返回 napi_object_expected(2)
            std::ptr::null_mut(),
            resource,
            0,
            1,
            std::ptr::null_mut(),
            None,
            std::ptr::null_mut(),
            Some(on_task),
            &mut tsfn,
        )
    };
    if status != napi::OK {
        return Err(format!("create_threadsafe_function 失败: {status}"));
    }
    Ok(tsfn)
}

// ------------------------------------------------------------ 客户端对象

thread_local! {
    /// 已落位的根：N-API 的值只是主线程上的指针，缓存也只能放主线程。
    static CACHE: std::cell::RefCell<HashMap<String, usize>> = std::cell::RefCell::new(HashMap::new());
}

/// 丢掉落位的根，下次重新取。
///
/// 会话会换：客户端每登录一次就往后排一个（`nt_1`…`nt_9`），换过去以后手里
/// 这个会话上最近会话服务里的消息服务就成了空指针。宿主发现取不到会话列表时
/// 调这个，让下一次取会话重新挑一个活的。
fn forget_roots() {
    CACHE.with(|cache| cache.borrow_mut().clear());
}

/// 会话还没初始化时回给宿主的话。
///
/// 宿主那边按这句话认「客户端还在登录」，会等一会儿再问 ——
/// `crates/qqnt/src/bridge.rs` 的 `NOT_READY` 是同一句约定：两个 crate 互不依赖
/// （proton 是注入客户端的独立模块），改这里要同步改那边。
const NOT_READY: &str = "客户端还没就绪：会话还没初始化";

/// 根对象：从 `boot.json` 里读「哪个模块、哪个类、怎么拿实例」，拿到就缓存。
///
/// 标了 `pick` 的根（会话）不能按配置顺序取第一个非空的：内核里同时躺着好几个
/// 会话，只有正在登录的那个被初始化过。挑错的症状很迷惑 —— 消息监听照样收得到
/// 消息（消息服务是内核级的），但最近会话服务里连消息服务都是空指针，回执就是
/// `msg service is nullptr`，会话列表永远拉不到。所以这种根要试出活的再用。
fn root_value(env: Env, name: &str) -> Result<Value, String> {
    let boot = BOOT.get().ok_or("桥配置没加载")?;
    let spec = boot
        .roots
        .get(name)
        .ok_or_else(|| format!("未配置的根: {name}"))?;

    if let Some(reference) = CACHE.with(|cache| cache.borrow().get(name).copied()) {
        if let Some(value) = reference_value(env, reference) {
            // 缓存里的会话可能已经失效：客户端每登录一次就往后排一个会话，旧的那个
            // 上消息服务成了空指针。这种会话问什么都只会得到「客户端没有
            // getBuddyList」这种看不懂的话，不如重新挑一个活的。
            if !spec.pick || service(env, value, "getMsgService").is_some() {
                return Ok(value);
            }
            forget_roots();
        }
    }

    let module = require(env, &format!("{}/{}", boot.dir.display(), spec.module))?;
    let factory = value::named_any(env, module, &spec.factory)
        .ok_or_else(|| format!("模块里没有 {}", spec.factory))?;

    // 工具类的静态方法直接挂在类上，没有实例可取：直接用类本身当根
    if spec.direct {
        remember(env, name, factory.clone());
        return Ok(factory);
    }

    if spec.pick {
        if let Some(found) = pick_session(env, factory, spec) {
            remember(env, name, found);
            return Ok(found);
        }
        // 一个都不活（多半还没登录）：先按配置顺序给一个，但**不缓存** ——
        // 缓存了就会一直用它，登录完成后也换不回来。
        static WARNED: AtomicBool = AtomicBool::new(false);
        if !WARNED.swap(true, Ordering::Relaxed) {
            log(
                &boot,
                &format!("还没有可用的会话（{name}），先按配置顺序取一个"),
            );
        }
        let fallback = attempt(env, factory, spec, name)?;
        // 连消息服务都还没有的会话就是还没初始化：拿它去问只会得到
        // 「客户端没有 getBuddyList」这种看不懂的话，看不出是「还没登录好」。
        // 直接回一句「还没就绪」，宿主见到会等一会儿再来问（见 NOT_READY）。
        if service(env, fallback, "getMsgService").is_none() {
            return Err(NOT_READY.to_string());
        }
        return Ok(fallback);
    }

    let found = attempt(env, factory, spec, name)?;
    remember(env, name, found);
    Ok(found)
}

/// 按配置顺序取第一个非空的实例。
fn attempt(env: Env, factory: Value, spec: &Root, name: &str) -> Result<Value, String> {
    let mut last = String::from("没有可用入口");
    // 全落空时把原因写进客户端日志：宿主那边只看到一句「取不到 session」，
    // 分不清是「类上根本没有这个入口」还是「入口在、每个 id 都回空」
    let mut missing = 0usize;
    let mut empty: Vec<String> = Vec::new();
    for attempt in &spec.attempts {
        let Some(method) = value::named_any(env, factory, &attempt.call) else {
            missing += 1;
            continue;
        };
        if value::kind(env, method) != T_FUNCTION {
            missing += 1;
            continue;
        }
        let argv = arguments(env, Some(&attempt.args), None)?;
        match invoke(env, factory, method, &argv) {
            Ok(found) => {
                let kind = value::kind(env, found);
                if kind != T_UNDEFINED && kind != T_NULL {
                    return Ok(found);
                }
                if empty.len() < 4 {
                    empty.push(attempt.args.to_string());
                }
            }
            Err(error) => last = error,
        }
    }
    if let Some(boot) = BOOT.get() {
        // 取不到实例时宿主会反复重试，细节只记前几次，免得把 boot.log 刷满
        static FAILS: AtomicUsize = AtomicUsize::new(0);
        if FAILS.fetch_add(1, Ordering::Relaxed) < 3 {
            log(
                boot,
                &format!(
                    "取不到 {name}：{} 个入口缺失，{} 个回空{}，最后错误：{last}",
                    missing,
                    empty.len(),
                    if empty.is_empty() {
                        String::new()
                    } else {
                        format!("（如 {}）", empty.join(" "))
                    }
                ),
            );
        }
    }
    Err(format!("取不到 {name}：{last}"))
}

/// 落位成功后记一笔，下次同一个根不再重新取。
fn remember(env: Env, name: &str, value: Value) {
    if let Some(reference) = make_reference(env, value) {
        CACHE.with(|cache| cache.borrow_mut().insert(name.to_string(), reference));
    }
}

/// 挑出「客户端正在用的那个会话」。
///
/// 候选来自三处：内核自己报的 id（启动会话包装器的 `getSessionIdList`，最可靠）、
/// 类上的静态入口（有的版本有），以及配置里的顺序。判据是「消息服务在不在」+
/// 「最近会话服务能不能列出列表」：没被客户端启用的会话，消息服务是空指针，
/// 列表接口一律回 `msg service is nullptr` —— 这种会话挑上了也拿不到会话列表。
fn pick_session(env: Env, factory: Value, spec: &Root) -> Option<Value> {
    let mut ids: Vec<String> = Vec::new();
    if let Some(method) = value::named_any(env, factory, "getSessionIdList") {
        if value::kind(env, method) == T_FUNCTION {
            if let Ok(list) = invoke(env, factory, method, &[]) {
                for id in value::read(env, list)
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
                {
                    if let Some(id) = id.as_str() {
                        ids.push(id.to_string());
                    }
                }
            }
        }
    }
    if let Some(boot) = BOOT.get() {
        for id in kernel_ids(env, boot) {
            if !ids.iter().any(|known| known == &id) {
                ids.push(id);
            }
        }
    }
    for candidate in &spec.attempts {
        if let Some(Json::String(id)) = candidate.args.get(0) {
            if !ids.iter().any(|known| known == id) {
                ids.push(id.clone());
            }
        }
    }

    // 一个都挑不出来时，把候选与逐个结果写进客户端日志：宿主那边只会收到
    // 一句「取不到 session」，看不出是入口没有、id 不对，还是全都不是活的
    static REPORTED: AtomicBool = AtomicBool::new(false);
    let mut report: Vec<String> = Vec::new();

    let Some(get) = value::named_any(env, factory, "getNTWrapperSession") else {
        if !REPORTED.swap(true, Ordering::Relaxed) {
            if let Some(boot) = BOOT.get() {
                log(
                    boot,
                    &format!("{} 上没有 getNTWrapperSession", spec.factory),
                );
            }
        }
        return None;
    };
    if value::kind(env, get) != T_FUNCTION {
        if !REPORTED.swap(true, Ordering::Relaxed) {
            if let Some(boot) = BOOT.get() {
                log(
                    boot,
                    &format!("{} 上的 getNTWrapperSession 不是函数", spec.factory),
                );
            }
        }
        return None;
    }
    // 分数：0 不可用（消息服务是空的）；1 服务都在但列表还空着（登录刚完，
    // 客户端还没同步下来）；2 服务都在且能列出会话。挑分最高的那个。
    let mut best: Option<(u8, Value, String)> = None;
    for id in ids {
        let Some(arg) = value::string(env, &id) else {
            continue;
        };
        let Ok(session) = invoke(env, factory, get, &[arg]) else {
            report.push(format!("{id}: 调用失败"));
            continue;
        };
        let kind = value::kind(env, session);
        if kind == T_UNDEFINED || kind == T_NULL {
            report.push(format!("{id}: 空"));
            continue;
        }
        let score = session_score(env, session);
        report.push(format!("{id}: {score} 分"));
        if score == 0 {
            continue;
        }
        if best
            .as_ref()
            .map(|(top, _, _)| score > *top)
            .unwrap_or(true)
        {
            best = Some((score, session, id.clone()));
        }
        // 满分就没必要再看别的会话了
        if score == 2 {
            break;
        }
    }
    if let Some((_, session, id)) = best {
        if let Some(boot) = BOOT.get() {
            log(boot, &format!("挑中会话 {id}"));
        }
        return Some(session);
    }
    if !REPORTED.swap(true, Ordering::Relaxed) {
        if let Some(boot) = BOOT.get() {
            log(
                boot,
                &format!("没有活的会话，逐个结果：{}", report.join("，")),
            );
        }
    }
    None
}

/// 会话自己能用吗：消息服务在、最近会话服务能列列表。
///
/// 2 = 都能用且列表里有东西；1 = 服务都在、列表还空着；0 = 消息服务是空的
/// （客户端没启用这个会话，问什么都是 `msg service is nullptr`）。
fn session_score(env: Env, session: Value) -> u8 {
    // 消息服务是空的说明这个会话没被客户端启用：列表接口一律回
    // 「msg service is nullptr」，会话列表永远拿不到，分数直接判死
    if service(env, session, "getMsgService").is_none() {
        return 0;
    }
    let Some(service) = service(env, session, "getRecentContactService") else {
        return 0;
    };
    for (method, args) in recent_tries() {
        let Some(call) = value::named_any(env, service, method) else {
            continue;
        };
        if value::kind(env, call) != T_FUNCTION {
            continue;
        }
        let Ok(argv) = arguments(env, Some(&args), None) else {
            continue;
        };
        let Ok(raw) = invoke(env, service, call, &argv) else {
            continue;
        };
        let raw = value::read(env, raw);
        if raw.get("errCode").and_then(Json::as_i64).unwrap_or(0) != 0 {
            continue;
        }
        return match recent_count(&raw) == 0 {
            true => 1,
            false => 2,
        };
    }
    0
}

/// 取最近会话列表的几种姿势：不同版本只认其中一种，参数个数也不一样。
///
/// 判活/打分只用同步这几种：异步那个回的是 Promise，`invoke` 拿到的是 Promise
/// 本身，判不出有没有会话。
fn recent_tries() -> Vec<(&'static str, Json)> {
    vec![
        ("getRecentContactListSync", json!([])),
        ("getRecentContactListSyncLimit", json!([])),
        ("getRecentContactListSnapShot", json!([100])),
        ("getRecentContactListSnapShot", json!([true])),
    ]
}

/// 回执里的会话条数。形状各版本不一样（有的套一层 `info`），按常见的键往下找。
fn recent_count(raw: &Json) -> usize {
    match raw {
        Json::Array(items) => {
            if items.iter().any(|item| item.get("peerUid").is_some()) {
                return items.len();
            }
            items.iter().map(recent_count).max().unwrap_or(0)
        }
        Json::Object(_) => [
            "sortedContactList",
            "changedList",
            "recentContactList",
            "contactList",
            "list",
            "result",
            "data",
            "info",
        ]
        .iter()
        .filter_map(|key| raw.get(*key))
        .map(recent_count)
        .max()
        .unwrap_or(0),
        _ => 0,
    }
}

/// 会话上的某个服务：是函数就零参调一次，回空就当没有。
fn service(env: Env, session: Value, method: &str) -> Option<Value> {
    let found = value::named_any(env, session, method)?;
    let found = if value::kind(env, found) == T_FUNCTION {
        invoke(env, session, found, &[]).ok()?
    } else {
        found
    };
    let kind = value::kind(env, found);
    if kind == T_UNDEFINED || kind == T_NULL {
        return None;
    }
    Some(found)
}

/// 内核自己认的会话 id。
///
/// `getSessionIdList` 只在 `NodeIQQNTStartupSessionWrapper` 的原型上（类上没有
/// 这个静态），所以得先弄一个实例：`create` 与 `createWithModuleList` 两个静态
/// 入口都试，都不成就当没有 —— 候选里还有配置里那份顺序兜着。
fn kernel_ids(env: Env, boot: &Boot) -> Vec<String> {
    let mut out = Vec::new();
    let Ok(module) = require(env, &format!("{}/wrapper.node", boot.dir.display())) else {
        return out;
    };
    let Some(class) = value::named_any(env, module, "NodeIQQNTStartupSessionWrapper") else {
        return out;
    };
    let mut instance = None;
    for entry in ["create", "createWithModuleList"] {
        let Some(method) = value::named_any(env, class, entry) else {
            continue;
        };
        if value::kind(env, method) != T_FUNCTION {
            continue;
        }
        if let Ok(found) = invoke(env, class, method, &[]) {
            let kind = value::kind(env, found);
            if kind != T_UNDEFINED && kind != T_NULL {
                instance = Some(found);
                break;
            }
        }
    }
    let Some(instance) = instance else { return out };
    let Some(method) = value::named_any(env, instance, "getSessionIdList") else {
        return out;
    };
    if value::kind(env, method) != T_FUNCTION {
        return out;
    }
    if let Ok(list) = invoke(env, instance, method, &[]) {
        for id in value::read(env, list)
            .as_array()
            .cloned()
            .unwrap_or_default()
        {
            if let Some(id) = id.as_str() {
                out.push(id.to_string());
            }
        }
    }
    out
}

/// 按路径往下走，中途的函数一律零参调用（服务都是这么拿的）。
fn resolve(env: Env, start: Value, path: &[String]) -> Result<Value, String> {
    let mut current = start;
    for key in path {
        let next =
            value::named_any(env, current, key).ok_or_else(|| format!("客户端没有 {key}"))?;
        let kind = value::kind(env, next);
        if kind == T_UNDEFINED || kind == T_NULL {
            return Err(format!("{key} 是空的"));
        }
        current = if kind == T_FUNCTION {
            invoke(env, current, next, &[])?
        } else {
            next
        };
    }
    Ok(current)
}

/// 调用一个客户端方法，出错时把挂起的异常取出来并清掉，别让它污染后续调用。
pub(crate) fn invoke(
    env: Env,
    owner: Value,
    method: Value,
    argv: &[Value],
) -> Result<Value, String> {
    let api = napi::api().ok_or("N-API 未就绪")?;
    let mut out: Value = std::ptr::null_mut();
    let status =
        unsafe { (api.call_function)(env, owner, method, argv.len(), argv.as_ptr(), &mut out) };
    if status != napi::OK {
        let detail = take_exception(env);
        return Err(match detail.is_empty() {
            true => format!("客户端调用失败: {status}"),
            false => format!("客户端调用失败: {status}: {detail}"),
        });
    }
    Ok(out)
}

/// 把挂起的异常取出来看它的 `message`：客户端到底抱怨什么，只有它知道。
fn take_exception(env: Env) -> String {
    let Some(clear) = napi::clear_exception() else {
        return String::new();
    };
    let mut thrown: Value = std::ptr::null_mut();
    if unsafe { clear(env, &mut thrown) } != napi::OK || thrown.is_null() {
        return String::new();
    }
    // Error 的 message / stack 是非枚举属性，只能按名字取
    for key in ["message", "stack"] {
        let Some(field) = value::named(env, thrown, key) else {
            continue;
        };
        if value::kind(env, field) != napi::T_STRING {
            continue;
        }
        if let Some(text) = value::read(env, field).as_str() {
            let first = text.lines().next().unwrap_or_default().trim();
            if !first.is_empty() {
                return first.to_string();
            }
        }
    }
    String::new()
}

fn object(env: Env) -> Result<Value, String> {
    let api = napi::api().ok_or("N-API 未就绪")?;
    let mut out: Value = std::ptr::null_mut();
    if unsafe { (api.create_object)(env, &mut out) } != napi::OK {
        return Err("建不了对象".into());
    }
    Ok(out)
}

fn make_reference(env: Env, value: Value) -> Option<usize> {
    let api = napi::api()?;
    let mut reference: Ref = std::ptr::null_mut();
    if unsafe { (api.create_reference)(env, value, 1, &mut reference) } != napi::OK {
        return None;
    }
    Some(reference as usize)
}

fn reference_value(env: Env, reference: usize) -> Option<Value> {
    let api = napi::api()?;
    let mut out: Value = std::ptr::null_mut();
    if unsafe { (api.get_reference_value)(env, reference as Ref, &mut out) } != napi::OK {
        return None;
    }
    Some(out)
}

/// 宿主的 `require`。
///
/// 主进程是 CommonJS，但 `require` 是**模块作用域**的局部变量，全局对象上那个
/// 同名属性并不是函数（实测调用会失败）。所以拿不到就直接用内置 `module`
/// 造一个 —— 这条路不依赖宿主模块系统，哪一版都能用。
pub(crate) fn require(env: Env, path: &str) -> Result<Value, String> {
    let global = value::global(env).ok_or("拿不到全局对象")?;
    let target = value::string(env, path).ok_or("参数不合法")?;

    if let Some(candidate) = value::named(env, global, "require") {
        if value::kind(env, candidate) == T_FUNCTION {
            return invoke(env, global, candidate, &[target]);
        }
    }

    let process = value::named(env, global, "process").ok_or("拿不到 process")?;
    let builtin =
        value::named(env, process, "getBuiltinModule").ok_or("拿不到 getBuiltinModule")?;
    let name = value::string(env, "module").ok_or("参数不合法")?;
    let module = invoke(env, process, builtin, &[name])?;
    let create = value::named(env, module, "createRequire").ok_or("拿不到 createRequire")?;
    let base = value::string(env, &base_path()).ok_or("参数不合法")?;
    let require = invoke(env, module, create, &[base])?;
    invoke(env, global, require, &[target])
}

/// `createRequire` 要的基准路径：只需要一个绝对路径来定位模块解析的根，
/// 文件本身不必存在，所以直接指向客户端 app 目录下的桥配置。
fn base_path() -> String {
    let dir = BOOT
        .get()
        .map(|boot| boot.dir.display().to_string())
        .unwrap_or_default();
    format!("{dir}/nekyra/boot.json")
}

/// 把 JSON 数组变成调用参数。
/// 造一个「客户端把数据交回来」的回调。
///
/// 好友、群这类列表接口不接受同步返回：调用只回 `{result, errMsg}`，数据靠
/// 传进去的回调送回来。所以参数里留个位置给回调，调用后按「还在等」处理。
fn wait_callback(env: Env, id: &Json) -> Result<Value, String> {
    let api = napi::api().ok_or("N-API 未就绪")?;
    let key = CString::new("cb").map_err(|e| e.to_string())?;
    // 回调可能被调多次，这块数据只读不回收，宁可漏一点也别二次释放
    let data = Box::leak(Box::new(id.clone())) as *mut Json as *mut c_void;
    let mut callback: Value = std::ptr::null_mut();
    let status = unsafe {
        (api.create_function)(env, key.as_ptr(), 1, Some(on_callback), data, &mut callback)
    };
    if status != napi::OK {
        return Err(format!("造不了回调: {status}"));
    }
    Ok(callback)
}

/// 回调被调用：第一个参数就是数据，直接当兑现结果推回宿主。
unsafe extern "system" fn on_callback(env: Env, info: CallInfo) -> Value {
    let Some(api) = napi::api() else {
        return value::undefined(env);
    };
    let mut argc = 1usize;
    let mut argv = [std::ptr::null_mut() as Value; 1];
    let mut data: *mut c_void = std::ptr::null_mut();
    unsafe {
        (api.get_cb_info)(
            env,
            info,
            &mut argc,
            argv.as_mut_ptr(),
            std::ptr::null_mut(),
            &mut data,
        )
    };
    if data.is_null() {
        return value::undefined(env);
    }
    let id = unsafe { &*(data as *const Json) };
    let payload = if argc > 0 {
        value::read(env, argv[0])
    } else {
        Json::Null
    };
    push(json!({ "kind": "resolve", "id": id, "data": payload }));
    value::undefined(env)
}

/// 参数里有没有留回调位：`{"$callback": true}` 这种占位对象。
fn wants_callback(args: &Json) -> bool {
    args.as_array()
        .map(|items| items.iter().any(|item| item.get("$callback").is_some()))
        .unwrap_or(false)
}

fn arguments(env: Env, args: Option<&Json>, callback: Option<Value>) -> Result<Vec<Value>, String> {
    let list = match args {
        Some(Json::Array(items)) => items.clone(),
        Some(Json::Null) | None => Vec::new(),
        Some(other) => vec![other.clone()],
    };
    list.iter()
        .enumerate()
        .map(|(index, item)| match (item.get("$callback"), &callback) {
            // 回调位换成真回调，其余照常还原
            (Some(_), Some(cb)) => Ok(*cb),
            _ => value::write(env, item)
                .map_err(|error| format!("第 {index} 个参数转不过去: {error}")),
        })
        .collect()
}

fn strings(value: Option<&Json>) -> Vec<String> {
    value
        .and_then(Json::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Json::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

// ------------------------------------------------------------------ 配置

/// 本进程是不是我们拉起的那个实例。
///
/// 用户自己开的 QQ 和我们共用同一个代理模块，唯一的区别就在启动参数里的数据目录。
fn ours(boot: &Boot) -> bool {
    if boot.instance.trim().is_empty() {
        return true;
    }
    normalize(&own_command_line()).contains(&normalize(&boot.instance))
}

/// 命令行比对用：小写、去引号、斜杠统一成反斜杠。
fn normalize(text: &str) -> String {
    text.chars()
        .filter(|c| *c != '"')
        .map(|c| if c == '/' { '\\' } else { c })
        .collect::<String>()
        .to_ascii_lowercase()
}

/// 本进程的完整命令行。
#[cfg(windows)]
fn own_command_line() -> String {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCommandLineW() -> *const u16;
    }

    let mut text = Vec::new();
    unsafe {
        let raw = GetCommandLineW();
        if !raw.is_null() {
            let mut index = 0isize;
            while *raw.offset(index) != 0 {
                text.push(*raw.offset(index));
                index += 1;
            }
        }
    }
    String::from_utf16_lossy(&text)
}

/// 本进程的完整命令行。
///
/// Linux 上进程启动参数原样躺在 `/proc/self/cmdline` 里，`std::env::args()`
/// 读的就是它，不必再碰平台接口。
#[cfg(unix)]
fn own_command_line() -> String {
    std::env::args().collect::<Vec<_>>().join(" ")
}

/// 读 `nekyra/boot.json`。
fn load_boot() -> Option<Boot> {
    if let Some(boot) = BOOT.get() {
        return Some(boot.clone());
    }
    let home = crate::home_dir()?;
    let text = std::fs::read_to_string(home.join("boot.json")).ok()?;
    let raw: Json = serde_json::from_str(&text).ok()?;

    let host = raw
        .get("host")
        .and_then(Json::as_str)
        .unwrap_or("127.0.0.1")
        .to_string();
    let port = raw.get("port").and_then(Json::as_u64).unwrap_or(9228) as u16;
    let dir = raw
        .get("dir")
        .and_then(Json::as_str)
        .map(PathBuf::from)
        .or_else(|| home.parent().map(PathBuf::from))?;
    let log = raw
        .get("log")
        .and_then(Json::as_str)
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join("boot.log"));
    let silent = raw.get("silent").and_then(Json::as_bool).unwrap_or(false);
    let instance = raw
        .get("instance")
        .and_then(Json::as_str)
        .unwrap_or_default()
        .to_string();

    let mut roots = HashMap::new();
    if let Some(Json::Object(map)) = raw.get("roots") {
        for (name, spec) in map {
            let Some(module) = spec.get("module").and_then(Json::as_str) else {
                continue;
            };
            let Some(factory) = spec.get("factory").and_then(Json::as_str) else {
                continue;
            };
            let attempts = spec
                .get("attempts")
                .and_then(Json::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| {
                            Some(Attempt {
                                call: item.get("call")?.as_str()?.to_string(),
                                args: item.get("args").cloned().unwrap_or(json!([])),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            roots.insert(
                name.clone(),
                Root {
                    module: module.to_string(),
                    factory: factory.to_string(),
                    attempts,
                    pick: spec.get("pick").and_then(Json::as_bool).unwrap_or(false),
                    direct: spec.get("direct").and_then(Json::as_bool).unwrap_or(false),
                },
            );
        }
    }

    let boot = Boot {
        host,
        port,
        dir,
        log,
        silent,
        instance,
        roots,
    };
    let _ = BOOT.set(boot.clone());
    Some(boot)
}

/// 往 `boot.log` 追加一行，与宿主侧的日志对照着看。
fn log(boot: &Boot, text: &str) {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|span| span.as_millis())
        .unwrap_or(0);
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&boot.log)
    {
        let _ = writeln!(file, "[{stamp}] {text}");
    }
}
