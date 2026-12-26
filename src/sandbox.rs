//! One QuickJS isolate per session, on a thread of its own. Guest code calls
//! upstream tools through a single native `host` function; the async side
//! answers on the session's channel and the thread resolves the guest promise.

use crate::BoxFuture;
use crate::describe::{describe_target, target_server};
use crate::jsstr;
use crate::search::{SearchOptions, search_catalog};
use crate::types::{CallTrace, Calls, ExecuteResult, Limits, ServerNamespace, SharedCatalog, ToolCall, ToolKind};
use rquickjs::context::EvalOptions;
use rquickjs::{CatchResultExt, Context, Ctx, Function, Object, Persistent, Promise, Runtime, Value as JsValue};
use serde_json::{Map, Value};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::watch;

pub const OVERLAP_ERROR: &str = "Another execute is still running.";
const CLEARED: &str = "The session was cleared.";

/// Runs one upstream call. An `Err` reaches the guest as a rejected Error.
pub type Dispatcher = Arc<dyn Fn(ToolCall) -> BoxFuture<'static, Result<Value, String>> + Send + Sync>;
/// Registry matches for a query, merged into `codemode.search` results.
pub type Discover = Arc<dyn Fn(String) -> BoxFuture<'static, Option<Map<String, Value>>> + Send + Sync>;
/// Installs a registry server after a person confirms. Backs `codemode.install`.
pub type Installer = Arc<dyn Fn(String) -> BoxFuture<'static, Result<Value, String>> + Send + Sync>;
/// Settles when the named server has connected or failed, or every server when there is no name.
pub type WaitFor = Arc<dyn Fn(Option<String>) -> BoxFuture<'static, ()> + Send + Sync>;

#[derive(Clone, Default)]
pub struct SessionOptions {
    pub limits: Limits,
    pub discover: Option<Discover>,
    pub install: Option<Installer>,
    /// Set when servers may still be connecting. A program waits for each one it uses.
    pub wait_for: Option<WaitFor>,
    /// Called whenever the isolate is thrown away: reset, a poisoned run, or close.
    pub on_clear: Option<Arc<dyn Fn() + Send + Sync>>,
}

pub fn wrap_code(code: &str) -> String {
    let trimmed = code.trim();
    if looks_like_expression(trimmed) {
        // A function expression is called. Anything else that parses as an
        // expression, such as an IIFE the model already invoked, is its value.
        return format!(
            "(async () => {{\nconst __entry = ({trimmed});\nreturn typeof __entry === \"function\" ? await __entry() : await __entry;\n}})()"
        );
    }
    wrap_body(code)
}

fn wrap_body(code: &str) -> String {
    format!("(async () => {{\n{code}\n}})()")
}

fn looks_like_expression(trimmed: &str) -> bool {
    let after_async = |s: &str| -> Option<usize> {
        let rest = s.strip_prefix("async")?;
        Some(s.len() - rest.len())
    };
    // /^(async\s+)?function\b/
    let mut rest = trimmed;
    if let Some(n) = after_async(trimmed) {
        let tail = &trimmed[n..];
        let spaced = tail.trim_start_matches(is_js_space);
        if spaced.len() < tail.len() {
            rest = spaced;
        }
    }
    if let Some(tail) = rest.strip_prefix("function")
        && !tail.chars().next().is_some_and(|c| c.is_alphanumeric() || c == '_')
    {
        return true;
    }
    // /^(async\s*)?\(/
    let mut rest = trimmed;
    if let Some(n) = after_async(trimmed) {
        rest = trimmed[n..].trim_start_matches(is_js_space);
    }
    if rest.starts_with('(') || trimmed.starts_with('(') {
        return true;
    }
    trimmed.starts_with("async ")
}

fn is_js_space(c: char) -> bool {
    c.is_whitespace() || c == '\u{feff}'
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// What one execute owns. Budgets and the trace do not carry over to the next run.
struct RunShared {
    id: u64,
    /// Moves later while the run waits on a person (see `install`).
    deadline: AtomicU64,
    /// Host waits that do not count against the deadline.
    paused: AtomicU32,
    alive: AtomicBool,
    calls: Mutex<Vec<CallTrace>>,
    call_count: AtomicU64,
}

struct Host {
    catalog: SharedCatalog,
    dispatch: Dispatcher,
    options: SessionOptions,
}

impl Host {
    async fn serve(&self, kind: &str, payload: Value, run: &RunShared) -> Result<Value, String> {
        match kind {
            "call" => {
                let server = payload["server"].as_str().unwrap_or_default().to_string();
                let method = payload["method"].as_str().unwrap_or_default().to_string();
                let tool = payload["tool"].as_str().unwrap_or_default().to_string();
                let Some(input) = payload.get("input").and_then(Value::as_object).cloned() else {
                    return Err(format!("{server}.{method} expects an object argument"));
                };
                self.call_tool(ToolCall { server, method, tool, input }, run).await
            }
            "search" => {
                let query = payload["query"].as_str().unwrap_or_default().to_string();
                let options = &payload["options"];
                let server = options.get("server").and_then(Value::as_str);
                let limit = options.get("limit").and_then(Value::as_f64).map(|n| n as i64);
                let mut local = {
                    let catalog = self.catalog.read().unwrap_or_else(|e| e.into_inner());
                    search_catalog(&catalog, &query, SearchOptions { server, limit })?
                };
                if let Some(discover) = &self.options.discover
                    && let Some(extra) = discover(query).await
                {
                    local.extend(extra);
                }
                Ok(Value::Object(local))
            }
            "describe" => {
                let target = payload["target"].as_str().unwrap_or_default();
                let catalog = self.catalog.read().unwrap_or_else(|e| e.into_inner());
                describe_target(&catalog, target).map(Value::String)
            }
            "install" => {
                let Some(install) = &self.options.install else {
                    return Err("Installing servers is off. Start mcptocodemode with --registry to turn it on.".into());
                };
                let name = payload["name"].as_str().unwrap_or_default().to_string();
                // Waiting on a person does not spend the run's time budget.
                run.paused.fetch_add(1, Ordering::SeqCst);
                let started = now_ms();
                let result = install(name).await;
                run.paused.fetch_sub(1, Ordering::SeqCst);
                run.deadline.fetch_add(now_ms().saturating_sub(started), Ordering::SeqCst);
                result
            }
            other => Err(format!("Unknown host request {other}")),
        }
    }

    /// Each call is charged to the run it started in.
    async fn call_tool(&self, call: ToolCall, run: &RunShared) -> Result<Value, String> {
        if now_ms() > run.deadline.load(Ordering::SeqCst) {
            return Err("Execution timed out".into());
        }
        let count = run.call_count.fetch_add(1, Ordering::SeqCst) + 1;
        if count > self.options.limits.max_calls {
            return Err(format!("Stopped after {} tool calls", self.options.limits.max_calls));
        }
        let started = now_ms();
        let (server, method) = (call.server.clone(), call.method.clone());
        let result = (self.dispatch)(call).await;
        run.calls.lock().unwrap().push(CallTrace { server, method, ok: result.is_ok(), ms: now_ms() - started });
        result
    }
}

enum Msg {
    Execute { code: String, run: Arc<RunShared>, reset: bool, reply: tokio::sync::oneshot::Sender<ExecuteResult> },
    Complete { run: u64, id: u64, result: Result<String, String>, rebind: bool },
    Shutdown,
}

struct Worker {
    tx: mpsc::Sender<Msg>,
    /// Dropped to end a wait the thread is blocked on.
    stop: watch::Sender<()>,
    thread: Option<std::thread::JoinHandle<()>>,
}

/// One QuickJS isolate kept across execute calls. `let`, `const`, and function
/// declarations live inside each run's async function and do not survive. The
/// `state` global, and anything else put on `globalThis`, does.
pub struct SandboxSession {
    host: Arc<Host>,
    worker: Mutex<Option<Worker>>,
    busy: Arc<AtomicBool>,
    next_run: AtomicU64,
}

struct BusyGuard(Arc<AtomicBool>);

impl Drop for BusyGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

impl SandboxSession {
    pub fn new(catalog: SharedCatalog, dispatch: Dispatcher, options: SessionOptions) -> Self {
        SandboxSession {
            host: Arc::new(Host { catalog, dispatch, options }),
            worker: Mutex::new(None),
            busy: Arc::new(AtomicBool::new(false)),
            next_run: AtomicU64::new(1),
        }
    }

    pub async fn execute(&self, code: &str, timeout_ms: u64, reset: bool) -> ExecuteResult {
        if self.busy.swap(true, Ordering::SeqCst) {
            return ExecuteResult::failure(OVERLAP_ERROR);
        }
        let _guard = BusyGuard(self.busy.clone());
        let limits = self.host.options.limits;
        let length = jsstr::len(code) as u64;
        if length > limits.max_code_chars {
            return ExecuteResult::failure(format!("Code is {length} characters. The limit is {}.", limits.max_code_chars));
        }
        let run = Arc::new(RunShared {
            id: self.next_run.fetch_add(1, Ordering::SeqCst),
            deadline: AtomicU64::new(now_ms().saturating_add(timeout_ms)),
            paused: AtomicU32::new(0),
            alive: AtomicBool::new(true),
            calls: Mutex::new(Vec::new()),
            call_count: AtomicU64::new(0),
        });
        let (reply, answer) = tokio::sync::oneshot::channel();
        let sent = {
            let mut worker = self.worker.lock().unwrap();
            let worker = worker.get_or_insert_with(|| self.spawn());
            worker.tx.send(Msg::Execute { code: code.to_string(), run: run.clone(), reset, reply }).is_ok()
        };
        if !sent {
            return ExecuteResult::failure("The sandbox thread stopped");
        }
        let result = answer.await.unwrap_or_else(|_| ExecuteResult::failure("The sandbox thread stopped"));
        run.alive.store(false, Ordering::SeqCst);
        result
    }

    fn spawn(&self) -> Worker {
        let (tx, rx) = mpsc::channel();
        let (stop, stopped) = watch::channel(());
        let host = self.host.clone();
        let handle = tokio::runtime::Handle::current();
        let back = tx.clone();
        let thread = std::thread::Builder::new()
            .name("mcptocodemode-sandbox".into())
            .stack_size(8 * 1024 * 1024)
            .spawn(move || worker_main(Waiter { host, handle, stopped }, rx, back))
            .expect("sandbox thread");
        Worker { tx, stop, thread: Some(thread) }
    }

    /// Throw the isolate away. The next execute starts with an empty `state`.
    pub fn close(&self) {
        let worker = self.worker.lock().unwrap().take();
        match worker {
            Some(mut worker) => {
                let _ = worker.tx.send(Msg::Shutdown);
                drop(worker.stop);
                if let Some(thread) = worker.thread.take() {
                    // The thread only finishes the step it is on.
                    let _ = thread.join();
                }
            }
            None => {
                if let Some(on_clear) = &self.host.options.on_clear {
                    on_clear();
                }
            }
        }
    }
}

impl Drop for SandboxSession {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.get_mut().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = worker.tx.send(Msg::Shutdown);
        }
    }
}

/// One run in a session of its own, for callers that do not keep a CodeMode.
pub async fn run_in_sandbox(catalog: SharedCatalog, code: &str, dispatch: Dispatcher, limits: Limits, timeout_ms: u64) -> ExecuteResult {
    let session = SandboxSession::new(catalog, dispatch, SessionOptions { limits, ..Default::default() });
    let result = session.execute(code, timeout_ms, false).await;
    session.close();
    result
}

/// Waits on the sandbox thread for servers that are still connecting.
#[derive(Clone)]
struct Waiter {
    host: Arc<Host>,
    handle: tokio::runtime::Handle,
    stopped: watch::Receiver<()>,
}

impl Waiter {
    /// Block the guest until the server, or every server, has connected or
    /// failed. No guest code runs meanwhile, and the wait does not spend the
    /// run's time budget. Closing the session ends it.
    fn wait(&self, server: Option<&str>, run: &RunShared) {
        let Some(wait_for) = &self.host.options.wait_for else { return };
        let ready = wait_for(server.map(str::to_string));
        let mut stopped = self.stopped.clone();
        let started = now_ms();
        self.handle.block_on(async {
            tokio::select! {
                _ = ready => {}
                _ = stopped.changed() => {}
            }
        });
        run.deadline.fetch_add(now_ms().saturating_sub(started), Ordering::SeqCst);
    }
}

/// Method and tool name of each tool a server global gets.
fn method_pairs(server: &ServerNamespace) -> Vec<(String, String)> {
    server.tools.iter().filter(|t| t.kind != ToolKind::Protocol).map(|t| (t.method.clone(), t.name.clone())).collect()
}

/// Server idents a session bound, with the method names under each.
type Bound = Rc<RefCell<HashMap<String, HashSet<String>>>>;

/// Pending guest promises, the current run, and its logs. Shared with the native functions.
#[derive(Default)]
struct GuestState {
    run: Option<Arc<RunShared>>,
    logs: Vec<String>,
    next_id: u64,
    pending: HashMap<u64, (Persistent<Function<'static>>, Persistent<Function<'static>>)>,
}

struct Vm {
    state: Rc<RefCell<GuestState>>,
    helpers: Option<Persistent<Object<'static>>>,
    bound: Bound,
    context: Context,
    runtime: Runtime,
}

impl Drop for Vm {
    fn drop(&mut self) {
        // Every persistent handle has to go before the runtime does.
        self.helpers = None;
        let mut state = self.state.borrow_mut();
        state.pending.clear();
        state.run = None;
    }
}

const PRELUDE: &str = r#"(function (host, hostLog, waitServer) {
  const P = Promise, E = Error, G = globalThis;
  const stringify = JSON.stringify, parse = JSON.parse, isArray = Array.isArray, define = Object.defineProperty;
  const isRecord = (v) => typeof v === "object" && v !== null && !isArray(v);
  const named = (fn, name) => { define(fn, "name", { value: name }); return fn; };
  const dump = (v) => {
    const t = typeof v;
    if (v === null || (t !== "object" && t !== "function")) return v;
    try {
      const text = stringify(v);
      if (text === undefined) return String(v);
      const copy = parse(text);
      if (copy !== null && typeof copy === "object") {
        for (const key of ["name", "message", "stack"]) {
          if (copy[key] === undefined) {
            const value = v[key];
            if (value !== undefined) copy[key] = value;
          }
        }
      }
      return copy;
    } catch (error) {
      try { return String(v); } catch (inner) { return "[object]"; }
    }
  };
  const safeStringify = (v) => {
    try { const s = stringify(v); return s === undefined ? "undefined" : s; } catch (error) { return String(v); }
  };
  const text = (v) => { const d = dump(v); return typeof d === "string" ? d : safeStringify(d); };
  const consoleObject = {};
  for (const level of ["log", "info", "warn", "error"]) {
    consoleObject[level] = named(function (...args) {
      const line = args.map(text).join(" ");
      hostLog((level === "log" || level === "info" ? line : level + ": " + line).slice(0, 1000));
    }, level);
  }
  G.console = consoleObject;
  const call = (kind, payload) => new P((resolve, reject) => {
    const refused = host(kind, stringify(payload), resolve, reject);
    if (refused) reject(new E(refused));
  });
  const str = (v) => (typeof v === "string" ? v : "");
  G.codemode = {
    install: named(function (...args) { return call("install", { name: str(args[0]) }); }, "install"),
    search: named(function (...args) {
      const options = dump(args[1]);
      return call("search", { query: str(args[0]), options: isRecord(options) ? options : {} });
    }, "search"),
    describe: named(function (...args) { return call("describe", { target: str(args[0]) }); }, "describe"),
  };
  G.state = {};
  const method = (ident, name, tool, label) => named(function (...args) {
    const input = args.length === 0 || args[0] === undefined ? {} : dump(args[0]);
    if (!isRecord(input)) return P.reject(new E(ident + "." + name + " expects an object argument"));
    return call("call", { server: ident, method: name, tool, input });
  }, label);
  const group = (ident, groupName, actions) => {
    const out = {};
    for (const action of actions) {
      const name = groupName + "." + action;
      out[action] = method(ident, name, name, action);
    }
    return out;
  };
  const bindServer = (ident, fresh, tools, groups) => {
    try {
      let ns;
      if (fresh) {
        if (typeof G[ident] !== "undefined") return false;
        ns = {};
        G[ident] = ns;
      } else {
        ns = G[ident];
        if (typeof ns !== "object" || ns === null) return false;
      }
      for (const [name, tool] of tools) ns[name] = method(ident, name, tool, name);
      if (groups) {
        ns.resources = group(ident, "resources", ["list", "read", "templates"]);
        ns.prompts = group(ident, "prompts", ["list", "get"]);
      }
      return true;
    } catch (error) {
      return false;
    }
  };
  const ownProperty = Object.getOwnPropertyDescriptor;
  const connecting = { __proto__: null };
  const unbindConnecting = (ident) => {
    const own = ownProperty(G, ident);
    if (own && own.get === connecting[ident]) delete G[ident];
    delete connecting[ident];
  };
  return {
    bindServer,
    // The global of a server that is still connecting waits for it on first
    // use, then is what bindServer makes, or undefined if the server failed.
    bindConnecting(idents) {
      for (const ident in connecting) unbindConnecting(ident);
      for (const ident of idents) {
        if (typeof G[ident] !== "undefined") continue;
        const get = () => {
          unbindConnecting(ident);
          const tools = waitServer(ident);
          if (tools) bindServer(ident, true, parse(tools), true);
          return G[ident];
        };
        const set = (value) => { unbindConnecting(ident); G[ident] = value; };
        connecting[ident] = get;
        define(G, ident, { get, set, enumerable: true, configurable: true });
      }
    },
    settle: (v) => P.resolve(v),
    makeError: (message) => new E(message),
    toJson(v) {
      const d = dump(v);
      if (d === undefined) return "null";
      const s = stringify(d, (key, item) => (typeof item === "bigint" ? String(item) : item));
      return s === undefined ? "null" : s;
    },
    readError(e) {
      const d = dump(e);
      if (typeof d === "string") return d;
      if (d && typeof d === "object" && "message" in d) {
        const name = d.name ? String(d.name) + ": " : "";
        return name + String(d.message ?? d);
      }
      return safeStringify(d);
    },
    isSyntaxError(e) {
      const d = dump(e);
      return typeof d === "object" && d !== null && d.name === "SyntaxError";
    },
  };
})"#;

fn eval_options() -> EvalOptions {
    let mut options = EvalOptions::default();
    options.strict = false;
    options.filename = Some("eval.js".into());
    options
}

fn js_error<'js>(ctx: &Ctx<'js>, error: rquickjs::Error) -> JsValue<'js> {
    match error {
        rquickjs::Error::Exception => ctx.catch(),
        other => rquickjs::String::from_str(ctx.clone(), &other.to_string())
            .map(|s| s.into_value())
            .unwrap_or_else(|_| JsValue::new_undefined(ctx.clone())),
    }
}

struct Thread {
    host: Arc<Host>,
    waiter: Waiter,
    rx: mpsc::Receiver<Msg>,
    tx: mpsc::Sender<Msg>,
    vm: Option<Vm>,
    closing: bool,
}

fn worker_main(waiter: Waiter, rx: mpsc::Receiver<Msg>, tx: mpsc::Sender<Msg>) {
    let mut thread = Thread { host: waiter.host.clone(), waiter, rx, tx, vm: None, closing: false };
    while !thread.closing {
        let Ok(msg) = thread.rx.recv() else { break };
        match msg {
            Msg::Execute { code, run, reset, reply } => {
                let result = thread.execute(&code, &run, reset);
                let _ = reply.send(result);
            }
            // An answer for a run that already ended.
            Msg::Complete { .. } => {}
            Msg::Shutdown => break,
        }
    }
    thread.clear();
}

enum Outcome {
    Ok(Value),
    Err { error: String, poisoned: bool },
}

impl Thread {
    fn clear(&mut self) {
        self.vm = None;
        if let Some(on_clear) = &self.host.options.on_clear {
            on_clear();
        }
    }

    fn execute(&mut self, code: &str, run: &Arc<RunShared>, reset: bool) -> ExecuteResult {
        if reset {
            self.clear();
        }
        if self.vm.is_none() {
            match self.create_vm() {
                Ok(vm) => self.vm = Some(vm),
                Err(error) => {
                    return ExecuteResult::failure(format!("{error}. {CLEARED}"));
                }
            }
        }
        self.ensure_bindings();
        let vm = self.vm.as_ref().expect("vm");
        {
            let mut state = vm.state.borrow_mut();
            state.run = Some(run.clone());
            state.logs.clear();
        }
        let deadline_run = run.clone();
        vm.runtime.set_interrupt_handler(Some(Box::new(move || now_ms() > deadline_run.deadline.load(Ordering::SeqCst))));

        let outcome = self.evaluate(code, run);

        // End the run: free resolvers of calls the guest did not wait for.
        run.alive.store(false, Ordering::SeqCst);
        let logs = match &self.vm {
            Some(vm) => {
                let mut state = vm.state.borrow_mut();
                state.pending.clear();
                state.run = None;
                std::mem::take(&mut state.logs)
            }
            None => Vec::new(),
        };
        let calls: Vec<CallTrace> = run.calls.lock().unwrap().clone();
        let trace = || Calls::Trace(calls.iter().map(|c| (c.server.clone(), c.method.clone(), c.ok, c.ms)).collect());
        let (result, poisoned) = match outcome {
            Outcome::Ok(value) => {
                let calls = if calls.iter().all(|c| c.ok) { summarize(&calls) } else { trace() };
                (ExecuteResult { ok: true, result: Some(value), error: None, logs, calls }, false)
            }
            Outcome::Err { error, poisoned } => {
                let error = if poisoned { format!("{error}. {CLEARED}") } else { error };
                (ExecuteResult { ok: false, result: None, error: Some(error), logs, calls: trace() }, poisoned)
            }
        };
        if poisoned {
            self.clear();
        } else if let Some(vm) = &self.vm {
            vm.runtime.set_interrupt_handler(None);
        }
        result
    }

    fn create_vm(&self) -> Result<Vm, String> {
        let runtime = Runtime::new().map_err(|e| e.to_string())?;
        // The runtime lives as long as the session, so the memory cap is the session's.
        runtime.set_memory_limit(self.host.options.limits.memory_bytes as usize);
        runtime.set_max_stack_size(1024 * 1024);
        let context = Context::full(&runtime).map_err(|e| e.to_string())?;
        let state: Rc<RefCell<GuestState>> = Rc::default();
        let bound = Bound::default();
        let helpers = context.with(|ctx| -> Result<Persistent<Object<'static>>, String> {
            let prelude: Function = ctx.eval_with_options(PRELUDE, eval_options()).map_err(|e| e.to_string())?;
            let host = self.host_function(&ctx, state.clone()).map_err(|e| e.to_string())?;
            let log_state = state.clone();
            let host_log = Function::new(ctx.clone(), move |line: String| {
                let mut state = log_state.borrow_mut();
                if state.run.is_some() && state.logs.len() < 200 {
                    state.logs.push(line);
                }
            })
            .map_err(|e| e.to_string())?;
            let wait_server = self.wait_function(&ctx, state.clone(), bound.clone()).map_err(|e| e.to_string())?;
            let helpers: Object = prelude.call((host, host_log, wait_server)).catch(&ctx).map_err(|e| e.to_string())?;
            Ok(Persistent::save(&ctx, helpers))
        })?;
        Ok(Vm { state, helpers: Some(helpers), bound, context, runtime })
    }

    /// `waitServer(ident)`: block until the server has connected, and return
    /// its method pairs as JSON. Empty when it failed.
    fn wait_function<'js>(&self, ctx: &Ctx<'js>, state: Rc<RefCell<GuestState>>, bound: Bound) -> rquickjs::Result<Function<'js>> {
        let waiter = self.waiter.clone();
        Function::new(ctx.clone(), move |ident: String| -> String {
            let Some(run) = state.borrow().run.clone() else { return String::new() };
            waiter.wait(Some(&ident), &run);
            let catalog = waiter.host.catalog.read().unwrap_or_else(|e| e.into_inner());
            let Some(server) = catalog.servers.iter().find(|s| s.ident == ident && s.error.is_none() && !s.connecting()) else {
                return String::new();
            };
            let pairs = method_pairs(server);
            let methods = pairs.iter().map(|(method, _)| method.clone()).chain(["resources".into(), "prompts".into()]).collect();
            bound.borrow_mut().insert(ident, methods);
            serde_json::json!(pairs).to_string()
        })
    }

    /// `host(kind, payload, resolve, reject)`: start one host request. Returns
    /// a message when the request is refused outright.
    fn host_function<'js>(&self, ctx: &Ctx<'js>, state: Rc<RefCell<GuestState>>) -> rquickjs::Result<Function<'js>> {
        let host = self.host.clone();
        let tx = self.tx.clone();
        let waiter = self.waiter.clone();
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, kind: String, payload: String, resolve: Function<'js>, reject: Function<'js>| -> String {
                let mut guest = state.borrow_mut();
                let Some(run) = guest.run.clone().filter(|run| run.alive.load(Ordering::SeqCst)) else {
                    return "Execution already finished".into();
                };
                guest.next_id += 1;
                let id = guest.next_id;
                guest.pending.insert(id, (Persistent::save(&ctx, resolve), Persistent::save(&ctx, reject)));
                drop(guest);
                let payload: Value = serde_json::from_str(&payload).unwrap_or(Value::Null);
                match kind.as_str() {
                    "search" => waiter.wait(payload["options"]["server"].as_str().filter(|name| !name.is_empty()), &run),
                    "describe" => waiter.wait(payload["target"].as_str().map(target_server), &run),
                    _ => {}
                }
                let host = host.clone();
                let tx = tx.clone();
                waiter.handle.spawn(async move {
                    let result = host.serve(&kind, payload, &run).await;
                    let result = result.map(|value| value.to_string());
                    let _ = tx.send(Msg::Complete { run: run.id, id, result, rebind: kind == "install" });
                });
                String::new()
            },
        )
    }

    /// Bind every connected server and method the isolate does not have yet. A
    /// server that connected after the last run appears now. A global the guest
    /// already defined under that name is left alone. A server that is still
    /// connecting gets a global that waits for it.
    fn ensure_bindings(&mut self) {
        let Some(vm) = self.vm.as_ref() else { return };
        let mut connecting: Vec<String> = Vec::new();
        let mut servers: Vec<(String, Vec<(String, String)>)> = Vec::new();
        for server in &self.host.catalog.read().unwrap_or_else(|e| e.into_inner()).servers {
            if server.connecting() && self.host.options.wait_for.is_some() {
                connecting.push(server.ident.clone());
            } else if server.error.is_none() {
                servers.push((server.ident.clone(), method_pairs(server)));
            }
        }
        let Some(helpers) = vm.helpers.clone() else { return };
        let bound = &vm.bound;
        vm.context.with(|ctx| {
            let Ok(helpers) = helpers.restore(&ctx) else { return };
            let Ok(bind) = helpers.get::<_, Function>("bindServer") else { return };
            let _ = helpers.get::<_, Function>("bindConnecting").and_then(|f| f.call::<_, ()>((connecting,)));
            for (ident, tools) in servers {
                let (fresh, missing, groups) = {
                    let bound = bound.borrow();
                    let methods = bound.get(&ident);
                    let missing: Vec<(String, String)> =
                        tools.into_iter().filter(|(method, _)| !methods.is_some_and(|m| m.contains(method))).collect();
                    (methods.is_none(), missing, !methods.is_some_and(|m| m.contains("resources")))
                };
                if !fresh && missing.is_empty() && !groups {
                    continue;
                }
                let pairs: Vec<Vec<String>> = missing.iter().map(|(m, t)| vec![m.clone(), t.clone()]).collect();
                let ok: bool = bind.call((ident.as_str(), fresh, pairs, groups)).unwrap_or(false);
                if !ok {
                    continue;
                }
                let mut bound = bound.borrow_mut();
                let entry = bound.entry(ident).or_default();
                entry.extend(missing.into_iter().map(|(m, _)| m));
                if groups {
                    entry.insert("resources".into());
                    entry.insert("prompts".into());
                }
            }
        });
    }

    fn evaluate(&mut self, code: &str, run: &Arc<RunShared>) -> Outcome {
        let trimmed = code.trim();
        let vm = self.vm.as_ref().expect("vm");
        let helpers = vm.helpers.clone().expect("helpers");
        // Evaluate, then keep the settled promise.
        let started = vm.context.with(|ctx| -> Result<Persistent<Promise<'static>>, (String, bool)> {
            let helpers = helpers.clone().restore(&ctx).map_err(|e| (e.to_string(), false))?;
            let mut evaluated = ctx.eval_with_options::<JsValue, _>(wrap_code(code), eval_options()).map_err(|e| js_error(&ctx, e));
            if let Err(error) = &evaluated
                && looks_like_expression(trimmed)
                && is_syntax_error(&helpers, error.clone())
            {
                // `(a).b(); return c` starts like an expression but is a function body.
                evaluated = ctx.eval_with_options::<JsValue, _>(wrap_body(code), eval_options()).map_err(|e| js_error(&ctx, e));
            }
            match evaluated {
                Err(error) => {
                    let message = read_error(&helpers, error);
                    let poisoned = is_poison(&message);
                    Err((normalize_error(&message), poisoned))
                }
                Ok(value) => {
                    let settle: Function = helpers.get("settle").map_err(|e| (e.to_string(), true))?;
                    let promise: Promise = settle.call((value,)).map_err(|e| (e.to_string(), true))?;
                    Ok(Persistent::save(&ctx, promise))
                }
            }
        });
        let promise = match started {
            Ok(promise) => promise,
            Err((error, poisoned)) => return Outcome::Err { error, poisoned },
        };

        loop {
            self.pump(run);
            let Some(vm) = self.vm.as_ref() else {
                return Outcome::Err { error: "The session was closed".into(), poisoned: true };
            };
            let settled = vm.context.with(|ctx| {
                let promise = promise.clone().restore(&ctx).ok()?;
                let helpers = helpers.clone().restore(&ctx).ok()?;
                match promise.state() {
                    rquickjs::promise::PromiseState::Pending => None,
                    rquickjs::promise::PromiseState::Resolved => {
                        let value: JsValue = promise.result::<JsValue>()?.ok()?;
                        let to_json: Function = helpers.get("toJson").ok()?;
                        Some(match to_json.call::<_, String>((value,)) {
                            Ok(text) => Outcome::Ok(serde_json::from_str(&text).unwrap_or(Value::Null)),
                            Err(error) => {
                                let message = read_error(&helpers, js_error(&ctx, error));
                                Outcome::Err { poisoned: is_poison(&message), error: normalize_error(&message) }
                            }
                        })
                    }
                    rquickjs::promise::PromiseState::Rejected => {
                        let reason = match promise.result::<JsValue>() {
                            Some(Err(error)) => js_error(&ctx, error),
                            Some(Ok(value)) => value,
                            None => JsValue::new_undefined(ctx.clone()),
                        };
                        let message = read_error(&helpers, reason);
                        Some(Outcome::Err { poisoned: is_poison(&message), error: normalize_error(&message) })
                    }
                }
            });
            if let Some(outcome) = settled {
                self.pump(run);
                return outcome;
            }
            // Wait for a host answer, or for the wall clock. A pause moves the deadline.
            let left = (run.deadline.load(Ordering::SeqCst) + 500) as i64 - now_ms() as i64;
            let paused = run.paused.load(Ordering::SeqCst) > 0;
            if !paused && left <= 0 {
                return Outcome::Err { error: "Execution timed out".into(), poisoned: true };
            }
            let wait = if paused { 100 } else { left.max(1) as u64 };
            match self.rx.recv_timeout(Duration::from_millis(wait)) {
                Ok(Msg::Complete { run: run_id, id, result, rebind }) => {
                    if run_id == run.id && run.alive.load(Ordering::SeqCst) {
                        if rebind {
                            // Bind it now, so the rest of this program can call it.
                            self.ensure_bindings();
                        }
                        self.complete(id, result);
                    }
                }
                Ok(Msg::Execute { reply, .. }) => {
                    let _ = reply.send(ExecuteResult::failure(OVERLAP_ERROR));
                }
                Ok(Msg::Shutdown) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                    self.closing = true;
                    return Outcome::Err { error: "The session was closed".into(), poisoned: true };
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
    }

    fn complete(&mut self, id: u64, result: Result<String, String>) {
        let Some(vm) = self.vm.as_ref() else { return };
        let Some((resolve, reject)) = vm.state.borrow_mut().pending.remove(&id) else { return };
        let helpers = vm.helpers.clone();
        vm.context.with(|ctx| {
            let (Ok(resolve), Ok(reject)) = (resolve.restore(&ctx), reject.restore(&ctx)) else { return };
            match result {
                Ok(text) => {
                    let value = ctx.json_parse(text).unwrap_or_else(|_| JsValue::new_null(ctx.clone()));
                    let _ = resolve.call::<_, ()>((value,));
                }
                Err(message) => {
                    // An Error, so guest code can read `error.message` in a catch.
                    let error = helpers
                        .and_then(|h| h.restore(&ctx).ok())
                        .and_then(|h| h.get::<_, Function>("makeError").ok())
                        .and_then(|make| make.call::<_, JsValue>((message.as_str(),)).ok())
                        .unwrap_or_else(|| JsValue::new_undefined(ctx.clone()));
                    let _ = reject.call::<_, ()>((error,));
                }
            }
        });
    }

    fn pump(&self, run: &RunShared) {
        if !run.alive.load(Ordering::SeqCst) {
            return;
        }
        let Some(vm) = self.vm.as_ref() else { return };
        vm.context.with(|ctx| {
            // A job that throws is dropped; the rest still run.
            for _ in 0..100_000 {
                if ctx.drain_jobs().is_ok() {
                    break;
                }
            }
        });
    }
}

fn is_syntax_error<'js>(helpers: &Object<'js>, error: JsValue<'js>) -> bool {
    helpers.get::<_, Function>("isSyntaxError").and_then(|f| f.call::<_, bool>((error,))).unwrap_or(false)
}

fn read_error<'js>(helpers: &Object<'js>, error: JsValue<'js>) -> String {
    if let Some(text) = error.as_string().and_then(|s| s.to_string().ok()) {
        return text;
    }
    match helpers.get::<_, Function>("readError").and_then(|f| f.call::<_, String>((error,))) {
        Ok(text) => text,
        // Reading the error needs memory too. Only a run out of it gets here.
        Err(_) => "InternalError: out of memory".into(),
    }
}

/// A run that hit the deadline or the memory cap leaves the isolate in an unknown state.
fn is_poison(message: &str) -> bool {
    let lower = message.to_lowercase();
    lower.contains("interrupted") || lower.contains("out of memory") || lower.contains("execution timed out")
}

fn normalize_error(message: &str) -> String {
    if message.contains("interrupted") { "Execution timed out".into() } else { message.to_string() }
}

/// One entry per method, in first-call order, with the time summed.
fn summarize(calls: &[CallTrace]) -> Calls {
    let mut out: Vec<(String, String, u64, u64)> = Vec::new();
    for call in calls {
        match out.iter_mut().find(|e| e.0 == call.server && e.1 == call.method) {
            Some(entry) => {
                entry.2 += 1;
                entry.3 += call.ms;
            }
            None => out.push((call.server.clone(), call.method.clone(), 1, call.ms)),
        }
    }
    Calls::Summary(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wraps_expressions_and_bodies() {
        assert!(looks_like_expression("async () => 1"));
        assert!(looks_like_expression("async function f() {}"));
        assert!(looks_like_expression("function () {}"));
        assert!(looks_like_expression("(1)"));
        assert!(looks_like_expression("async(x) => x"));
        assert!(!looks_like_expression("functional()"));
        assert!(!looks_like_expression("return 1"));
        assert!(wrap_code("return 1").starts_with("(async () => {\nreturn 1"));
    }
}
