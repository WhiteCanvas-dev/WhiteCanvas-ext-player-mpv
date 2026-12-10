// player-mpv: 動画の再生を mpv に任せる Native Extension（T285）。
//
// 本体の「再生を引き受ける Extension」の決まり（api-reference §2.11 の `player:<id>.*`）を、mpv で実装する。
// 本体は自分の窓（WebView は透明）のハンドルを渡し、この処理はその窓の中に mpv の映像を描く。
// 操作部は本体の画面（HTML）のままで、再生・シークなどの依頼がここへ届く。
//
// プロトコルは本体の Native Runtime と同じ（1 行 1 JSON-RPC 2.0、stdin → stdout）。
//
//   player:mpv.info     {}                                   → { id, label, ready, reason?, mode }
//   player:mpv.open     { window, hwnd, path, startSec?, paused?, volume?, muted?, loop? } → { ok }
//   player:mpv.command  { window, name, value? }             → { ok }
//                       name: play / pause / seek / frameStep / frameBackStep / setVolume / setMuted /
//                             setLoop / setSpeed / setMargins / setToggle（value: { id, active }）
//   player:mpv.state    { window }                           → { loaded, timeSec, durationSec, paused, ended, …,
//                                                             toggles, superResolution, videoFilter }
//                       toggles はビューアーの動画バーに出る切り替えのボタン（超解像・アップスケーラー）。
//                       superResolution・videoFilter・upscaleShader は確かめる用で、本体は読まない
//   player:mpv.close    { window }                           → { ok }
//   player:mpv.shaderPresets {}                              → { presets: [{ id, label, removable }] }
//                       設定「使用アップスケーラー」の選択肢（optionsFrom）。同梱のものと利用者が取り込んだもの（shaders.rs）
//   player:mpv.importShader  { paths }                       → { id }   設定の「参照…」で選んだ .glsl を取り込む
//   player:mpv.removeShader  { id }                          → { ok }   設定の「削除」。取り込んだものだけ消せる

#[cfg(windows)]
mod mpv;
mod shaders;

use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::thread;

/// 本体へ出した依頼の応答待ち（依頼の id → 応答を渡すチャネル）
type CoreWaiters = Arc<Mutex<HashMap<String, mpsc::Sender<Value>>>>;
static NEXT_CORE_ID: AtomicU64 = AtomicU64::new(1);
/// 開いた回の番号（`open` のたびに増やす）
static NEXT_OPEN_SEQ: AtomicU64 = AtomicU64::new(1);

/// この Extension の実行ファイルのあるフォルダ（`initialize` の `extensionDir`。libmpv-2.dll もここ）
static EXTENSION_DIR: OnceLock<PathBuf> = OnceLock::new();
/// この Extension のデータの置き場（`initialize` の `dataDir`。`<プロファイル>/ext-data/player-mpv`。入れ直しても残る）
static DATA_DIR: OnceLock<PathBuf> = OnceLock::new();

/// 取り込んだシェーダーの置き場
fn user_shader_dir() -> Option<PathBuf> {
    DATA_DIR.get().map(|d| d.join("shaders"))
}

/// この Extension のフォルダ（manifest.json のある所。同梱のシェーダーはこの下の `shaders/`）。
/// 本体が渡す `extensionDir` は実行ファイルのフォルダ（`bin/windows`）なので、manifest.json のある所まで上がる
fn extension_root() -> Option<PathBuf> {
    let start = EXTENSION_DIR.get().cloned().or_else(|| std::env::current_exe().ok().and_then(|p| p.parent().map(PathBuf::from)))?;
    start.ancestors().take(4).find(|dir| dir.join("manifest.json").is_file()).map(PathBuf::from)
}

struct Ctx {
    stdout: Arc<Mutex<io::Stdout>>,
    core_waiters: CoreWaiters,
    #[cfg(windows)]
    players: Arc<Mutex<HashMap<String, mpv::Player>>>,
    /// 窓ごとの、シークで手前に飛ぶ幅（秒。mpv の hr-seek-demuxer-offset）。開いた動画ごとに覚え直す（`seek_exact`）
    #[cfg(windows)]
    seek_offsets: Arc<Mutex<HashMap<String, f64>>>,
    /// 窓ごとの、開いた回の番号と超解像の状態（`state` で本体へ返す。効いているかを確かめられるように）。
    /// 番号は、超解像を付ける間に別の動画が開かれていないかを見分けるためのもの
    #[cfg(windows)]
    super_res: Arc<Mutex<HashMap<String, (u64, Value)>>>,
    /// 窓ごとの、アップスケーラーの状態（`state` で本体へ返す）
    #[cfg(windows)]
    shader: Arc<Mutex<HashMap<String, Value>>>,
}

impl Clone for Ctx {
    fn clone(&self) -> Self {
        Self {
            stdout: self.stdout.clone(),
            core_waiters: self.core_waiters.clone(),
            #[cfg(windows)]
            players: self.players.clone(),
            #[cfg(windows)]
            seek_offsets: self.seek_offsets.clone(),
            #[cfg(windows)]
            super_res: self.super_res.clone(),
            #[cfg(windows)]
            shader: self.shader.clone(),
        }
    }
}

fn main() {
    // 本体の窓は画面の拡大率（125%・150% など）を自分で扱う。この処理も同じにしないと、Windows が座標を縮めて見せるので、
    // mpv の窓が本体の窓より小さくなる（150% の画面で 1920×1200 の窓に 1280×800 の映像の窓ができた）
    #[cfg(windows)]
    // SAFETY: 処理の最初に 1 回だけ呼ぶ。失敗しても（古い Windows など）そのまま続ける
    unsafe {
        use windows_sys::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let stdin = io::stdin();
    let ctx = Ctx {
        stdout: Arc::new(Mutex::new(io::stdout())),
        core_waiters: Arc::new(Mutex::new(HashMap::new())),
        #[cfg(windows)]
        players: Arc::new(Mutex::new(HashMap::new())),
        #[cfg(windows)]
        seek_offsets: Arc::new(Mutex::new(HashMap::new())),
        #[cfg(windows)]
        super_res: Arc::new(Mutex::new(HashMap::new())),
        #[cfg(windows)]
        shader: Arc::new(Mutex::new(HashMap::new())),
    };

    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("[player-mpv] JSON parse error: {e}");
                continue;
            }
        };

        // method の無い行は、こちらから本体へ出した依頼の応答。待っているスレッドに渡す
        if req.get("method").is_none() {
            let key = req.get("id").map(|v| v.to_string()).unwrap_or_default();
            if let Some(tx) = ctx.core_waiters.lock().unwrap().remove(&key) {
                let _ = tx.send(req);
            }
            continue;
        }

        let id = req.get("id").cloned().unwrap_or(Value::Null);
        let method = req.get("method").and_then(|m| m.as_str()).unwrap_or("").to_string();
        let params = req.get("params").cloned().unwrap_or(Value::Null);

        match method.as_str() {
            "initialize" => {
                if let Some(dir) = params.get("extensionDir").and_then(|v| v.as_str()) {
                    let _ = EXTENSION_DIR.set(PathBuf::from(dir));
                }
                if let Some(dir) = params.get("dataDir").and_then(|v| v.as_str()) {
                    let _ = DATA_DIR.set(PathBuf::from(dir));
                }
                write_line(&ctx.stdout, &ok(id, json!({ "ok": true, "pluginVersion": env!("CARGO_PKG_VERSION"), "parallel": true })));
            }
            "shutdown" => {
                // mpv を止めてから終わる（映像の窓を残さない）
                #[cfg(windows)]
                ctx.players.lock().unwrap().clear();
                write_line(&ctx.stdout, &ok(id, json!({ "ok": true })));
                break;
            }
            // 依頼ごとにスレッドで処理する（状態の問い合わせが、時間のかかる open を待たないように）
            _ => {
                let ctx = ctx.clone();
                thread::spawn(move || {
                    let response = match dispatch(&ctx, &method, &params) {
                        Ok(result) => ok(id, result),
                        Err(message) => json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32000, "message": message } }),
                    };
                    write_line(&ctx.stdout, &response);
                });
            }
        }
    }
}

#[cfg(not(windows))]
fn dispatch(_ctx: &Ctx, method: &str, _params: &Value) -> Result<Value, String> {
    match method {
        "player:mpv.info" => Ok(json!({ "id": "mpv", "label": "mpv", "ready": false, "reason": "unsupported_platform", "mode": "fallback" })),
        "player:mpv.shaderPresets" => Ok(shader_presets()),
        "player:mpv.importShader" => import_shader(_params),
        "player:mpv.removeShader" => remove_shader(_params),
        other => Err(format!("未対応のメソッド: {other}")),
    }
}

#[cfg(windows)]
fn dispatch(ctx: &Ctx, method: &str, params: &Value) -> Result<Value, String> {
    match method {
        "player:mpv.info" => Ok(info(ctx)),
        "player:mpv.open" => open(ctx, params),
        "player:mpv.command" => command(ctx, params),
        "player:mpv.state" => state(ctx, params),
        "player:mpv.shaderPresets" => Ok(shader_presets()),
        "player:mpv.importShader" => import_shader(params),
        "player:mpv.removeShader" => remove_shader(params),
        "player:mpv.close" => {
            let window = str_param(params, "window")?;
            // 取り出して、鍵を離してから壊す（mpv の終了は少し時間がかかる）。
            // 窓ごとの記録は mpv の鍵を持ったまま消す。本体は前の動画の close と次の動画の open を同時に送ることがあり、
            // 鍵の外で消すと、先に済んだ open が書いた記録まで消してしまう
            let player = {
                let mut players = ctx.players.lock().unwrap();
                ctx.seek_offsets.lock().unwrap().remove(window);
                ctx.super_res.lock().unwrap().remove(window);
                ctx.shader.lock().unwrap().remove(window);
                players.remove(window)
            };
            drop(player);
            Ok(json!({ "ok": true }))
        }
        other => Err(format!("未対応のメソッド: {other}")),
    }
}

fn str_param<'a>(params: &'a Value, name: &str) -> Result<&'a str, String> {
    params.get(name).and_then(|v| v.as_str()).ok_or_else(|| format!("{name} が必要です"))
}

/// mpv の API。最初に要るときに DLL を読み、読めたら最後まで使い回す（読めなければ、次に聞かれたときにもう一度試す）
#[cfg(windows)]
fn api() -> Result<&'static mpv::Api, String> {
    static API: OnceLock<mpv::Api> = OnceLock::new();
    if let Some(api) = API.get() {
        return Ok(api);
    }
    let dir = EXTENSION_DIR.get().cloned().or_else(|| std::env::current_exe().ok().and_then(|p| p.parent().map(PathBuf::from)));
    let dir = dir.ok_or("Extension のフォルダが分かりません")?;
    let loaded = mpv::Api::load(&dir.join("libmpv-2.dll"))?;
    Ok(API.get_or_init(|| loaded))
}

/// この Extension の設定を本体から読む（`app.settings.get`）。読めなければ None
fn setting(ctx: &Ctx, key: &str) -> Option<Value> {
    let reply = call_core(ctx, "app.settings.get", json!({ "key": key }));
    reply.get("result").filter(|v| !v.is_null()).cloned()
}

#[cfg(windows)]
fn info(ctx: &Ctx) -> Value {
    // mode: "fallback" = 本体が再生できない動画だけ引き受ける / "all" = すべての動画を引き受ける
    let mode = match setting(ctx, "mode").as_ref().and_then(|v| v.as_str()) {
        Some("all") => "all",
        _ => "fallback",
    };
    match api() {
        Ok(_) => json!({ "id": "mpv", "label": "mpv", "ready": true, "mode": mode }),
        // DLL が無い・読めない。本体は「準備できていない」として案内を出す
        Err(reason) => json!({ "id": "mpv", "label": "mpv", "ready": false, "reason": reason, "mode": mode }),
    }
}

#[cfg(windows)]
fn open(ctx: &Ctx, params: &Value) -> Result<Value, String> {
    let window = str_param(params, "window")?.to_string();
    let path = str_param(params, "path")?;
    // 窓のハンドルは 64 ビットの整数。JSON の数値では桁が落ちうるので、文字列で受け取る
    let hwnd: isize = str_param(params, "hwnd")?.parse().map_err(|_| "hwnd が数値ではありません".to_string())?;
    let api = api()?;
    // 開くたびに読む（mpv を使い回していても、設定を変えたら次に開いた動画から効く）
    let super_res = super_res_setting(ctx, None);
    let shader = shader_setting(ctx, None);

    let mut players = ctx.players.lock().unwrap();
    // 同じ窓に描いている mpv があれば、次のファイルを読ませるだけ（窓が作り直されていたら mpv も作り直す）
    let reuse = players.get(&window).is_some_and(|p| p.parent() == hwnd);
    if !reuse {
        players.remove(&window);
        let hwdec = setting(ctx, "hwdec").and_then(|v| v.as_bool()).unwrap_or(true);
        let options: &[(&str, &str)] = &[
            // 最後まで再生しても閉じない（本体が次の動画を決める）
            ("keep-open", "yes"),
            ("idle", "yes"),
            ("hwdec", if hwdec { "auto-safe" } else { "no" }),
        ];
        // 止めたい機能。そのビルドに入っていない機能の設定は無い（設定しようとするとエラーになる）ので、無ければ飛ばす
        // コンパイルしたシェーダーの置き場。指定しないと動画を開くたびにコンパイルし直す（Direct3D 11 では遅く、
        // ArtCNN は 1 回 20 秒近くかかった）。データの置き場に持つので、Extension を入れ直しても残る
        let shader_cache = DATA_DIR.get().map(|d| d.join("shader-cache")).filter(|d| std::fs::create_dir_all(d).is_ok());
        let shader_cache = shader_cache.map(|d| d.to_string_lossy().to_string());
        let mut optional: Vec<(&str, &str)> = vec![
            // 操作は本体の画面（HTML）が受ける。mpv 自身の操作部・画面の上の文字・キー・マウスの受け取りは止める
            ("osc", "no"),
            ("osd-level", "0"),
            ("input-default-bindings", "no"),
            ("input-vo-keyboard", "no"),
            ("input-cursor", "no"),
            ("input-media-keys", "no"),
            ("cursor-autohide", "no"),
            // 利用者の mpv の設定・スクリプト・外部のダウンローダーは使わない
            ("config", "no"),
            ("load-scripts", "no"),
            ("ytdl", "no"),
            ("terminal", "no"),
        ];
        if let Some(dir) = shader_cache.as_deref() {
            optional.push(("gpu-shader-cache", "yes"));
            optional.push(("gpu-shader-cache-dir", dir));
        }
        players.insert(window.clone(), mpv::Player::create(api, hwnd, options, &optional)?);
    }
    let player = players.get_mut(&window).ok_or("mpv を作れませんでした")?;

    // 開く前に決めておくもの（開いてから変えると、最初の一瞬だけ前の状態で出る）
    if let Some(v) = params.get("volume").and_then(|v| v.as_f64()) {
        player.set("volume", &format!("{:.1}", (v * 100.0).clamp(0.0, 100.0)))?;
    }
    if let Some(v) = params.get("muted").and_then(|v| v.as_bool()) {
        player.set("mute", yes_no(v))?;
    }
    if let Some(v) = params.get("loop").and_then(|v| v.as_bool()) {
        player.set("loop-file", if v { "inf" } else { "no" })?;
    }
    player.set("pause", yes_no(params.get("paused").and_then(|v| v.as_bool()).unwrap_or(false)))?;
    // 途中から始めるときだけ位置を指定する。0 秒を指定すると、開いた直後に 0 秒へのシークが走り、
    // 中身が MPEG-TS の動画では最初のキーフレームより後ろ（キーフレームが 10 秒おきなら 10 秒）へ飛んでしまう
    let start = params.get("startSec").and_then(|v| v.as_f64()).unwrap_or(0.0);
    if start > 0.0 {
        player.set("start", &format!("{start:.3}"))?;
    } else {
        player.set("start", "none")?;
    }
    // 手前に飛ぶ幅は動画ごとに覚え直す（seek_exact）
    player.set("hr-seek-demuxer-offset", &format!("{DEFAULT_SEEK_OFFSET:.3}"))?;
    ctx.seek_offsets.lock().unwrap().insert(window.clone(), DEFAULT_SEEK_OFFSET);
    // 前の動画の超解像は外す（拡大率は動画の大きさで変わるので、読み込めてから付け直す）
    player.set("vf", "")?;
    // アップスケーラーは動画の大きさによらないので、読み込む前に付けておく（前の動画の分は付け替える）
    let shader_status = apply_shader(player, &shader);
    ctx.shader.lock().unwrap().insert(window.clone(), shader_status);
    let seq = NEXT_OPEN_SEQ.fetch_add(1, Ordering::Relaxed);
    ctx.super_res.lock().unwrap().insert(window.clone(), (seq, json!({ "mode": super_res.name() })));
    player.command(&["loadfile", path])?;
    player.lower_video_window();
    drop(players);

    if super_res != SuperRes::Off {
        // 動画の大きさは読み込めるまで分からない。待つ間も本体の操作を止めないように、別のスレッドで付ける
        let ctx = ctx.clone();
        thread::spawn(move || apply_super_res(&ctx, &window, seq, super_res));
    }
    Ok(json!({ "ok": true }))
}

/// 超解像の方式（mpv の `d3d11vpp` フィルターの `scaling-mode`。GPU の映像処理の部品で拡大する）
#[cfg(windows)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SuperRes {
    Off,
    /// NVIDIA の RTX Video Super Resolution（RTX 20 系以降。ドライバの設定で超解像をオンにする）
    Nvidia,
    /// Intel の Video Super Resolution
    Intel,
}

#[cfg(windows)]
impl SuperRes {
    /// 設定の「超解像をかける」（`super_resolution`）と「方式」（`super_resolution_method`）から決める
    fn from_settings(enabled: Option<bool>, method: Option<&str>) -> Self {
        if enabled != Some(true) {
            return Self::Off;
        }
        match method {
            Some("intel") => Self::Intel,
            _ => Self::Nvidia,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Nvidia => "nvidia",
            Self::Intel => "intel",
        }
    }
}

/// 設定から、今の超解像の方式を読む。`enabled` を渡すと「超解像をかける」はその値として扱う（ボタンで切り替えたとき）
#[cfg(windows)]
fn super_res_setting(ctx: &Ctx, enabled: Option<bool>) -> SuperRes {
    let enabled = enabled.or_else(|| setting(ctx, "super_resolution").and_then(|v| v.as_bool()));
    let method = setting(ctx, "super_resolution_method");
    SuperRes::from_settings(enabled, method.as_ref().and_then(|v| v.as_str()))
}

/// ビューアーの動画バーの切り替えのボタンの ID（超解像）
#[cfg(windows)]
const TOGGLE_SUPER_RES: &str = "super-resolution";
/// ビューアーの動画バーの切り替えのボタンの ID（アップスケーラー）
#[cfg(windows)]
const TOGGLE_SHADER: &str = "ai-upscale";
/// アップスケーラーのボタンのアイコン（魔法の杖）
#[cfg(windows)]
const SHADER_ICON: &str = r#"<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M4 20L15 9"/><path d="M14 4v2M14 10v2M10 8h2M16 8h2"/><path d="M19 13v2M18 14h2"/></svg>"#;
/// 超解像のボタンのアイコン（きらめき。色は本体の文字色に合わせる）
#[cfg(windows)]
const SUPER_RES_ICON: &str = r#"<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 3l1.9 5.1L19 10l-5.1 1.9L12 17l-1.9-5.1L5 10l5.1-1.9z"/><path d="M19 15l.9 2.1L22 18l-2.1.9L19 21l-.9-2.1L16 18l2.1-.9z"/></svg>"#;

/// ビューアーのボタンで超解像を切り替える。設定にも保存し（次に開く動画もこのまま）、再生中の動画にすぐ当てる
#[cfg(windows)]
fn set_super_res(ctx: &Ctx, window: &str, active: bool) -> Result<(), String> {
    if !ctx.players.lock().unwrap().contains_key(window) {
        return Err("この窓では再生していません".to_string());
    }
    let saved = call_core(ctx, "app.settings.set", json!({ "key": "super_resolution", "value": if active { "true" } else { "false" } }));
    if let Some(e) = saved.get("error") {
        return Err(format!("設定を保存できませんでした: {e}"));
    }
    let mode = super_res_setting(ctx, Some(active));
    // 番号を変えて、付けている途中のスレッドを止める
    let seq = NEXT_OPEN_SEQ.fetch_add(1, Ordering::Relaxed);
    {
        let players = ctx.players.lock().unwrap();
        let player = players.get(window).ok_or("この窓では再生していません")?;
        ctx.super_res.lock().unwrap().insert(window.to_string(), (seq, json!({ "mode": mode.name() })));
        if mode == SuperRes::Off {
            player.set("vf", "")?;
            return Ok(());
        }
    }
    let ctx = ctx.clone();
    let window = window.to_string();
    thread::spawn(move || apply_super_res(&ctx, &window, seq, mode));
    Ok(())
}

/// 設定の「アップスケーラー」（`upscale_shader`）と「種類」（`upscale_shader_preset`）から、
/// かけるものを決める。`enabled` を渡すと「アップスケーラー」はその値として扱う（ボタンで切り替えたとき）
#[cfg(windows)]
struct ShaderChoice {
    enabled: bool,
    preset: String,
    files: Result<Vec<PathBuf>, String>,
}

#[cfg(windows)]
fn shader_setting(ctx: &Ctx, enabled: Option<bool>) -> ShaderChoice {
    let enabled = enabled.or_else(|| setting(ctx, "upscale_shader").and_then(|v| v.as_bool())).unwrap_or(false);
    let preset = setting(ctx, "upscale_shader_preset")
        .and_then(|v| v.as_str().map(str::to_string))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| shaders::DEFAULT_PRESET.to_string());
    let files = if enabled {
        shaders::resolve(&preset, extension_root().as_deref(), user_shader_dir().as_deref())
    } else {
        Ok(Vec::new())
    };
    ShaderChoice { enabled, preset, files }
}

/// mpv にシェーダーを付け替える（オフなら外す）。返すのは `state` で見せる状態。
/// 付けられなかったとき（ファイルが無いなど）は、シェーダーなしで再生を続ける
#[cfg(windows)]
fn apply_shader(player: &mpv::Player, choice: &ShaderChoice) -> Value {
    // 一覧で渡すとパスの区切り（Windows では `;`）を含むパスが割れるので、1 つずつ足す
    let mut result = player.command(&["change-list", "glsl-shaders", "clr", ""]);
    let files = match (&choice.files, choice.enabled) {
        (_, false) => return json!({ "enabled": false, "preset": choice.preset }),
        (Err(e), true) => return json!({ "enabled": true, "preset": choice.preset, "active": false, "error": e }),
        (Ok(files), true) => files,
    };
    for file in files {
        if result.is_err() {
            break;
        }
        result = player.command(&["change-list", "glsl-shaders", "append", &file.to_string_lossy()]);
    }
    match result {
        Ok(()) => json!({ "enabled": true, "preset": choice.preset, "active": true, "files": files.len() }),
        Err(e) => {
            eprintln!("[player-mpv] シェーダーを付けられませんでした: {e}");
            let _ = player.command(&["change-list", "glsl-shaders", "clr", ""]);
            json!({ "enabled": true, "preset": choice.preset, "active": false, "error": e })
        }
    }
}

/// ビューアーのボタンでアップスケーラーを切り替える。設定にも保存し、再生中の動画にすぐ当てる
#[cfg(windows)]
fn set_shader(ctx: &Ctx, window: &str, active: bool) -> Result<(), String> {
    if !ctx.players.lock().unwrap().contains_key(window) {
        return Err("この窓では再生していません".to_string());
    }
    let saved = call_core(ctx, "app.settings.set", json!({ "key": "upscale_shader", "value": if active { "true" } else { "false" } }));
    if let Some(e) = saved.get("error") {
        return Err(format!("設定を保存できませんでした: {e}"));
    }
    let choice = shader_setting(ctx, Some(active));
    let players = ctx.players.lock().unwrap();
    let player = players.get(window).ok_or("この窓では再生していません")?;
    let status = apply_shader(player, &choice);
    ctx.shader.lock().unwrap().insert(window.to_string(), status);
    Ok(())
}

/// 設定「使用アップスケーラー」の選択肢（`optionsFrom`）
fn shader_presets() -> Value {
    let presets: Vec<Value> = shaders::list(extension_root().as_deref(), user_shader_dir().as_deref())
        .into_iter()
        .map(|p| json!({ "id": p.id, "label": p.label, "removable": p.removable }))
        .collect();
    json!({ "presets": presets })
}

/// 設定の「参照…」で選んだシェーダーを取り込む（`optionsFrom.import`）
fn import_shader(params: &Value) -> Result<Value, String> {
    let paths: Vec<PathBuf> = params
        .get("paths")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|p| p.as_str().map(PathBuf::from)).collect())
        .unwrap_or_default();
    let dir = user_shader_dir().ok_or("データの置き場が分かりません")?;
    let id = shaders::import(&dir, &paths)?;
    Ok(json!({ "id": id }))
}

/// 設定の「削除」で、取り込んだシェーダーを消す（`optionsFrom.remove`）
fn remove_shader(params: &Value) -> Result<Value, String> {
    let id = str_param(params, "id")?;
    let dir = user_shader_dir().ok_or("データの置き場が分かりません")?;
    shaders::remove(&dir, id)?;
    Ok(json!({ "ok": true }))
}

/// 拡大率の上限。これより大きくしても、超解像の部品が受け付けないか、拡大しきれずに重くなるだけ
#[cfg(windows)]
const MAX_SUPER_RES_SCALE: f64 = 4.0;
/// 画面の高さが分からないときに仮に使う高さ（px）
#[cfg(windows)]
const FALLBACK_DISPLAY_HEIGHT: f64 = 1080.0;

/// 動画の高さと画面の高さから拡大率を決める。画面の高さまで拡大する（全画面で画面いっぱいに出す大きさ）。
/// 動画がすでに画面と同じか大きければ None（拡大しないので超解像も要らない）
#[cfg(windows)]
fn super_res_scale(video_height: f64, display_height: f64) -> Option<f64> {
    if video_height <= 0.0 || display_height <= 0.0 {
        return None;
    }
    let scale = (display_height / video_height).min(MAX_SUPER_RES_SCALE);
    // 少しだけの拡大（1.05 倍など）は、超解像の効き目より部品を通す手間のほうが大きい
    if scale < 1.1 {
        return None;
    }
    // 拡大率を細かく刻むと、出す大きさが半端になる。0.25 刻みに丸める
    Some((scale * 4.0).round() / 4.0)
}

/// `window` で `seq` 回目に開いた動画が読み込めたら、動画の大きさに合わせて超解像のフィルターを付ける。
/// 付けられなかったとき（そのビルドにフィルターが無い・GPU が対応していない）は、超解像なしのまま再生を続ける
#[cfg(windows)]
fn apply_super_res(ctx: &Ctx, window: &str, seq: u64, mode: SuperRes) {
    // 待つ間に別の動画が開かれたら（番号が変わったら）、そちらの open が付け直すので何もしない
    let current = || ctx.super_res.lock().unwrap().get(window).is_some_and(|(s, _)| *s == seq);
    let set_status = |status: Value| {
        let mut map = ctx.super_res.lock().unwrap();
        if map.get(window).is_some_and(|(s, _)| *s == seq) {
            map.insert(window.to_string(), (seq, status));
        }
    };
    let begin = std::time::Instant::now();
    let (video_height, display_height) = loop {
        thread::sleep(std::time::Duration::from_millis(50));
        {
            let players = ctx.players.lock().unwrap();
            let Some(player) = players.get(window) else { return };
            if !current() {
                return;
            }
            if let Some(h) = player.get_f64("video-params/h").filter(|h| *h > 0.0) {
                let display = player.get_f64("display-height").filter(|h| *h > 0.0).unwrap_or(FALLBACK_DISPLAY_HEIGHT);
                break (h, display);
            }
        }
        // 開けない動画・音声だけの動画は、待つのをやめる
        if begin.elapsed() >= std::time::Duration::from_secs(10) {
            set_status(json!({ "mode": mode.name(), "active": false, "reason": "no_video" }));
            return;
        }
    };
    let Some(scale) = super_res_scale(video_height, display_height) else {
        set_status(json!({ "mode": mode.name(), "active": false, "reason": "not_needed", "videoHeight": video_height, "displayHeight": display_height }));
        return;
    };

    let filter = format!("d3d11vpp=scaling-mode={}:scale={scale}", mode.name());
    let result = {
        let players = ctx.players.lock().unwrap();
        let Some(player) = players.get(window) else { return };
        if !current() {
            return;
        }
        player.set("vf", &filter)
    };
    if let Err(e) = result {
        eprintln!("[player-mpv] 超解像のフィルターを付けられませんでした: {e}");
        set_status(json!({ "mode": mode.name(), "active": false, "reason": "filter_failed", "error": e }));
        return;
    }

    // 付けたあと、フィルターを通った映像の大きさで効いているかを見る。
    // mpv は、フィルターを使えない映像（GPU で復号していないなど）ではフィルターを外して再生を続ける
    thread::sleep(std::time::Duration::from_millis(500));
    let (out_height, vf) = {
        let players = ctx.players.lock().unwrap();
        let Some(player) = players.get(window) else { return };
        (player.get_f64("video-out-params/h"), player.get("vf"))
    };
    let active = out_height.is_some_and(|h| h > video_height * 1.05);
    set_status(json!({
        "mode": mode.name(),
        "active": active,
        "reason": if active { Value::Null } else { json!("not_applied") },
        "scale": scale,
        "videoHeight": video_height,
        "outputHeight": out_height,
        "displayHeight": display_height,
        "filter": vf,
    }));
}

fn yes_no(v: bool) -> &'static str {
    if v { "yes" } else { "no" }
}

/// 本体の決まりの操作（mpv の言葉ではなく、どのプレーヤーでも通じる名前）を mpv の操作に直す
#[cfg(windows)]
fn command(ctx: &Ctx, params: &Value) -> Result<Value, String> {
    let window = str_param(params, "window")?;
    let name = str_param(params, "name")?;
    let value = params.get("value");
    let number = || value.and_then(|v| v.as_f64()).ok_or_else(|| format!("{name} には数値の value が必要です"));
    let flag = || value.and_then(|v| v.as_bool()).ok_or_else(|| format!("{name} には真偽値の value が必要です"));

    // 位置（秒）へ正確に移る。シークは終わるまで見届けるので、鍵を持ったままにしない
    if name == "seek" {
        seek_exact(ctx, window, number()?.max(0.0))?;
        return Ok(json!({ "ok": true }));
    }
    if name == "setToggle" {
        let id = value.and_then(|v| v.get("id")).and_then(|v| v.as_str()).ok_or("setToggle には value.id が必要です")?;
        let active = value.and_then(|v| v.get("active")).and_then(|v| v.as_bool()).ok_or("setToggle には value.active が必要です")?;
        match id {
            TOGGLE_SUPER_RES => set_super_res(ctx, window, active)?,
            TOGGLE_SHADER => set_shader(ctx, window, active)?,
            other => return Err(format!("未対応の切り替え: {other}")),
        }
        return Ok(json!({ "ok": true }));
    }
    if name == "play" {
        // 最後まで再生したあとの「再生」は、頭から
        let ended = ctx.players.lock().unwrap().get(window).ok_or("この窓では再生していません")?.get_bool("eof-reached") == Some(true);
        if ended {
            seek_exact(ctx, window, 0.0)?;
        }
        ctx.players.lock().unwrap().get(window).ok_or("この窓では再生していません")?.set("pause", "no")?;
        return Ok(json!({ "ok": true }));
    }

    let players = ctx.players.lock().unwrap();
    let player = players.get(window).ok_or("この窓では再生していません")?;
    match name {
        "pause" => player.set("pause", "yes")?,
        "frameStep" => player.command(&["frame-step"])?,
        "frameBackStep" => player.command(&["frame-back-step"])?,
        // 音量は 0〜1（本体の <video> と同じ）
        "setVolume" => player.set("volume", &format!("{:.1}", (number()? * 100.0).clamp(0.0, 100.0)))?,
        "setMuted" => player.set("mute", yes_no(flag()?))?,
        "setLoop" => player.set("loop-file", if flag()? { "inf" } else { "no" })?,
        "setSpeed" => player.set("speed", &format!("{:.3}", number()?.clamp(0.05, 16.0)))?,
        // 映像を出す範囲。窓の端からの余白（窓の幅・高さに対する割合）。操作部やパネルの下に映像を出さない
        "setMargins" => {
            for (key, option) in [
                ("left", "video-margin-ratio-left"),
                ("top", "video-margin-ratio-top"),
                ("right", "video-margin-ratio-right"),
                ("bottom", "video-margin-ratio-bottom"),
            ] {
                let ratio = value.and_then(|v| v.get(key)).and_then(|v| v.as_f64()).unwrap_or(0.0);
                player.set(option, &format!("{:.4}", ratio.clamp(0.0, 0.9)))?;
            }
        }
        other => return Err(format!("未対応の操作: {other}")),
    }
    Ok(json!({ "ok": true }))
}

/// シークで手前に飛ぶ幅の既定（秒）。ふつうの録画（キーフレームが 1 秒以内）はこれで頼んだ位置に着く
#[cfg(windows)]
const DEFAULT_SEEK_OFFSET: f64 = 1.0;
/// 手前に飛ぶ幅の上限（秒）。広いほど、飛んでから頼んだ位置まで読み進める量が増える
#[cfg(windows)]
const MAX_SEEK_OFFSET: f64 = 60.0;

/// `target` 秒へ正確に移る。
///
/// mpv は、頼んだ位置より手前のキーフレームへ飛んでから、頼んだ位置まで読み進める。ところが目次の無い形式
/// （中身が MPEG-TS の動画）では、FFmpeg が頼んだ位置より**後ろ**のキーフレームに着くことがあり、そこからは戻れない
/// （キーフレームが 0.6 秒おきの動画で 3 秒を頼むと 3.6 秒、10 秒おきなら 10 秒に着いた）。
/// mpv の `hr-seek-demuxer-offset` だけ手前に飛ばしてこれを避け、それでも後ろに着いたら、
/// その動画のキーフレームの間隔が長いと見なして幅を広げて飛び直す。広げた幅はその動画の間覚えておく
/// （ループで頭に戻るときも、mpv がこの幅を使う）
#[cfg(windows)]
fn seek_exact(ctx: &Ctx, window: &str, target: f64) -> Result<(), String> {
    for _ in 0..4 {
        let offset = ctx.seek_offsets.lock().unwrap().get(window).copied().unwrap_or(DEFAULT_SEEK_OFFSET);
        let paused = {
            let players = ctx.players.lock().unwrap();
            let player = players.get(window).ok_or("この窓では再生していません")?;
            player.set("hr-seek-demuxer-offset", &format!("{offset:.3}"))?;
            player.command(&["seek", &format!("{target:.3}"), "absolute+exact"])?;
            player.get_bool("pause").unwrap_or(true)
        };
        let Some(pos) = wait_seek(ctx, window) else { return Ok(()) };
        // 再生中は見届けるまでの間にも進むので、少し緩く見る
        let tolerance = if paused { 0.05 } else { 0.4 };
        let over = pos - target;
        if over <= tolerance {
            return Ok(());
        }
        // 着いたキーフレームの 1 つ前が、どれだけ手前にあるかは分からない。倍々に広げて、数回のうちに届かせる
        // （キーフレームが 10 秒おきの動画で 8 秒を頼むと、1 → 6 → 16 秒と広げて 3 回目で着く）
        let next = ((offset + over) * 2.0).min(MAX_SEEK_OFFSET);
        if next <= offset + 0.01 {
            return Ok(());
        }
        ctx.seek_offsets.lock().unwrap().insert(window.to_string(), next);
    }
    Ok(())
}

/// 頼んだシークが終わるのを待って、着いた位置を返す（最大 3 秒。窓が閉じられたら None）
#[cfg(windows)]
fn wait_seek(ctx: &Ctx, window: &str) -> Option<f64> {
    let begin = std::time::Instant::now();
    let mut started = false;
    loop {
        thread::sleep(std::time::Duration::from_millis(20));
        let (seeking, pos) = {
            let players = ctx.players.lock().unwrap();
            let player = players.get(window)?;
            (player.get_bool("seeking").unwrap_or(false), player.get_f64("time-pos"))
        };
        let elapsed = begin.elapsed();
        if seeking {
            started = true;
        } else if started || elapsed >= std::time::Duration::from_millis(150) {
            // シークが始まって終わった。速く終わって「始まった」を見逃したときも、150ms 待てば終わっている
            return pos;
        }
        if elapsed >= std::time::Duration::from_secs(3) {
            return pos;
        }
    }
}

#[cfg(windows)]
fn state(ctx: &Ctx, params: &Value) -> Result<Value, String> {
    let window = str_param(params, "window")?;
    let mut players = ctx.players.lock().unwrap();
    let player = players.get_mut(window).ok_or("この窓では再生していません")?;
    // mpv の窓は開いてから少し遅れてできる。できたら WebView の下へ送る
    player.lower_video_window();
    // idle = 何も読めていない（開けなかった・まだ読み込み中）
    let idle = player.get_bool("idle-active").unwrap_or(true);
    let super_res = ctx.super_res.lock().unwrap().get(window).map(|(_, v)| v.clone()).unwrap_or(Value::Null);
    let super_res_on = super_res.get("mode").and_then(|v| v.as_str()).is_some_and(|m| m != "off");
    let shader = ctx.shader.lock().unwrap().get(window).cloned().unwrap_or(Value::Null);
    let shader_on = shader.get("enabled").and_then(|v| v.as_bool()).unwrap_or(false);
    Ok(json!({
        "loaded": !idle && player.get_f64("duration").is_some(),
        "failed": idle && player.get_bool("core-idle") == Some(true) && player.get("path").is_none(),
        "timeSec": player.get_f64("time-pos").unwrap_or(0.0),
        "durationSec": player.get_f64("duration").unwrap_or(0.0),
        "paused": player.get_bool("pause").unwrap_or(true),
        "ended": player.get_bool("eof-reached").unwrap_or(false),
        "volume": player.get_f64("volume").map(|v| v / 100.0).unwrap_or(1.0),
        "muted": player.get_bool("mute").unwrap_or(false),
        "speed": player.get_f64("speed").unwrap_or(1.0),
        "width": player.get_f64("width").unwrap_or(0.0),
        "height": player.get_f64("height").unwrap_or(0.0),
        "videoCodec": player.get("video-codec"),
        "audioCodec": player.get("audio-codec-name"),
        "hwdec": player.get("hwdec-current"),
        // 本体は読まない。効いているかを DevTools・回帰から確かめるためのもの
        // 本体のビューアーが動画バーにボタンとして並べる。label は表示言語の訳が無いときの文字
        "toggles": [{
            "id": TOGGLE_SUPER_RES,
            "label": "超解像",
            "labelKey": "playerMpv.toggle.superResolution",
            "icon": SUPER_RES_ICON,
            "active": super_res_on,
        }, {
            "id": TOGGLE_SHADER,
            "label": "アップスケーラー",
            "labelKey": "playerMpv.toggle.aiUpscale",
            "icon": SHADER_ICON,
            "active": shader_on,
        }],
        "superResolution": super_res,
        "videoFilter": player.get("vf"),
        "upscaleShader": shader,
        "glslShaders": player.get("glsl-shaders"),
        "renderPasses": player.get("vo-passes"),
    }))
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn scale_fills_display_height() {
        // 480p を 1080p の画面へ: 2.25 倍
        assert_eq!(super_res_scale(480.0, 1080.0), Some(2.25));
        // 360p を 1440p の画面へ: 4 倍
        assert_eq!(super_res_scale(360.0, 1440.0), Some(4.0));
        // 240p を 2160p の画面へ: 9 倍は上限の 4 倍
        assert_eq!(super_res_scale(240.0, 2160.0), Some(4.0));
        // 720p を 1080p の画面へ: 1.5 倍
        assert_eq!(super_res_scale(720.0, 1080.0), Some(1.5));
    }

    #[test]
    fn scale_skips_when_not_needed() {
        assert_eq!(super_res_scale(1080.0, 1080.0), None);
        assert_eq!(super_res_scale(2160.0, 1080.0), None);
        // 1.05 倍のような小さな拡大はしない
        assert_eq!(super_res_scale(1030.0, 1080.0), None);
        assert_eq!(super_res_scale(0.0, 1080.0), None);
    }

    #[test]
    fn mode_from_settings() {
        assert_eq!(SuperRes::from_settings(Some(true), Some("nvidia")), SuperRes::Nvidia);
        assert_eq!(SuperRes::from_settings(Some(true), Some("intel")), SuperRes::Intel);
        // 方式が無ければ NVIDIA（既定）
        assert_eq!(SuperRes::from_settings(Some(true), None), SuperRes::Nvidia);
        assert_eq!(SuperRes::from_settings(Some(false), Some("intel")), SuperRes::Off);
        assert_eq!(SuperRes::from_settings(None, Some("nvidia")), SuperRes::Off);
    }
}

/// 本体の app.* を呼んで応答を待つ。応答は { result } か { error }
fn call_core(ctx: &Ctx, method: &str, params: Value) -> Value {
    let core_id = format!("pm-{}", NEXT_CORE_ID.fetch_add(1, Ordering::Relaxed));
    let (tx, rx) = mpsc::channel();
    ctx.core_waiters.lock().unwrap().insert(Value::String(core_id.clone()).to_string(), tx);
    write_line(&ctx.stdout, &json!({ "jsonrpc": "2.0", "id": core_id, "method": method, "params": params }));
    match rx.recv_timeout(std::time::Duration::from_secs(10)) {
        Ok(reply) => match reply.get("error") {
            Some(e) => json!({ "error": e }),
            None => json!({ "result": reply.get("result").cloned().unwrap_or(Value::Null) }),
        },
        Err(_) => {
            ctx.core_waiters.lock().unwrap().remove(&Value::String(core_id).to_string());
            json!({ "error": { "code": -1, "message": "本体からの応答がありません" } })
        }
    }
}

fn ok(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn write_line(stdout: &Mutex<io::Stdout>, v: &Value) {
    let mut line = serde_json::to_string(v).unwrap_or_default();
    line.push('\n');
    let mut out = stdout.lock().unwrap_or_else(|e| e.into_inner());
    let _ = out.write_all(line.as_bytes());
    let _ = out.flush();
}
