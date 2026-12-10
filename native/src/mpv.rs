// mpv の部品（libmpv-2.dll）を実行時に読み、C の API（include/mpv/client.h）のうち使う分だけを呼ぶ。
//
// リンクせずに実行時に読むのは、LGPL の部品を利用者が差し替えられるようにするためと、
// DLL が無いときにこの Extension だけが「準備できていない」と答えられるようにするため。

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::path::Path;

use windows_sys::core::BOOL;
use windows_sys::Win32::Foundation::{HWND, LPARAM};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, GetClassNameW, SetWindowPos, HWND_BOTTOM, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
};

type Handle = *mut c_void;

/// 使う分だけの mpv の API。DLL は読んだら最後まで離さない
pub struct Api {
    create: unsafe extern "C" fn() -> Handle,
    set_option_string: unsafe extern "C" fn(Handle, *const c_char, *const c_char) -> c_int,
    initialize: unsafe extern "C" fn(Handle) -> c_int,
    command: unsafe extern "C" fn(Handle, *const *const c_char) -> c_int,
    set_property_string: unsafe extern "C" fn(Handle, *const c_char, *const c_char) -> c_int,
    get_property_string: unsafe extern "C" fn(Handle, *const c_char) -> *mut c_char,
    free: unsafe extern "C" fn(*mut c_void),
    terminate_destroy: unsafe extern "C" fn(Handle),
    error_string: unsafe extern "C" fn(c_int) -> *const c_char,
}

// 関数へのポインタだけを持つ。mpv のクライアント API はどのスレッドから呼んでもよい
unsafe impl Send for Api {}
unsafe impl Sync for Api {}

fn wide(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
}

fn cstr(s: &str) -> Result<CString, String> {
    CString::new(s).map_err(|_| "文字列に NUL が入っています".to_string())
}

impl Api {
    /// `dll`（libmpv-2.dll）を読む。無い・読めない・関数が足りないときは理由を返す
    // 変換先の関数の型は、入れる先のフィールドの型で決まる（1 つずつ書くと、型を 2 か所に書くことになる）
    #[allow(clippy::missing_transmute_annotations)]
    pub fn load(dll: &Path) -> Result<Self, String> {
        if !dll.exists() {
            return Err(format!("libmpv-2.dll がありません: {}", dll.display()));
        }
        // SAFETY: 読むのはこの Extension のフォルダの DLL。関数の型は client.h のとおり
        unsafe {
            let module = LoadLibraryW(wide(dll).as_ptr());
            if module.is_null() {
                return Err(format!("libmpv-2.dll を読めません: {}", dll.display()));
            }
            macro_rules! sym {
                ($name:literal) => {{
                    match GetProcAddress(module, concat!($name, "\0").as_ptr()) {
                        Some(f) => std::mem::transmute::<unsafe extern "system" fn() -> isize, _>(f),
                        None => return Err(format!("libmpv-2.dll に {} がありません", $name)),
                    }
                }};
            }
            Ok(Self {
                create: sym!("mpv_create"),
                set_option_string: sym!("mpv_set_option_string"),
                initialize: sym!("mpv_initialize"),
                command: sym!("mpv_command"),
                set_property_string: sym!("mpv_set_property_string"),
                get_property_string: sym!("mpv_get_property_string"),
                free: sym!("mpv_free"),
                terminate_destroy: sym!("mpv_terminate_destroy"),
                error_string: sym!("mpv_error_string"),
            })
        }
    }
}

/// 1 つの窓に描いている mpv
pub struct Player {
    api: &'static Api,
    handle: usize,
    /// 映像を描いている先（本体の窓）
    parent: isize,
    /// mpv の窓を本体の WebView の下へ送り終えたか
    lowered: bool,
}

// handle はポインタだが、mpv のクライアント API はスレッドをまたいで呼べる
unsafe impl Send for Player {}

impl Player {
    /// `parent`（本体の窓のハンドル）の中に映像を描く mpv を作る。`options` は初期化の前に渡す設定。
    /// `optional` は「あれば止めたい機能」の設定で、そのビルドに無ければ飛ばす
    /// （スクリプトの機能を入れていないビルドには、スクリプトで動く操作部（osc）を止める設定そのものが無い）
    pub fn create(
        api: &'static Api,
        parent: isize,
        options: &[(&str, &str)],
        optional: &[(&str, &str)],
    ) -> Result<Self, String> {
        // SAFETY: mpv_create は新しいハンドルを返す（失敗なら NULL）
        let handle = unsafe { (api.create)() };
        if handle.is_null() {
            return Err("mpv を作れませんでした".to_string());
        }
        let player = Self { api, handle: handle as usize, parent, lowered: false };
        // 映像は渡した窓の中に、mpv が自分の子の窓を作って描く
        player.set_option("wid", &parent.to_string())?;
        for (name, value) in options {
            player.set_option(name, value)?;
        }
        for (name, value) in optional {
            let _ = player.set_option(name, value);
        }
        // SAFETY: 作ったばかりのハンドル
        let code = unsafe { (api.initialize)(player.h()) };
        player.check(code, "mpv_initialize")?;
        Ok(player)
    }

    fn h(&self) -> Handle {
        self.handle as Handle
    }

    fn check(&self, code: c_int, what: &str) -> Result<(), String> {
        if code >= 0 {
            return Ok(());
        }
        // SAFETY: mpv_error_string は静的な文字列を返す
        let msg = unsafe { CStr::from_ptr((self.api.error_string)(code)) }.to_string_lossy().to_string();
        Err(format!("{what}: {msg}"))
    }

    fn set_option(&self, name: &str, value: &str) -> Result<(), String> {
        let (n, v) = (cstr(name)?, cstr(value)?);
        // SAFETY: どちらも NUL で終わる文字列
        let code = unsafe { (self.api.set_option_string)(self.h(), n.as_ptr(), v.as_ptr()) };
        self.check(code, name)
    }

    pub fn command(&self, args: &[&str]) -> Result<(), String> {
        let owned: Vec<CString> = args.iter().map(|a| cstr(a)).collect::<Result<_, _>>()?;
        let mut ptrs: Vec<*const c_char> = owned.iter().map(|c| c.as_ptr()).collect();
        ptrs.push(std::ptr::null());
        // SAFETY: NULL で終わる文字列の配列
        let code = unsafe { (self.api.command)(self.h(), ptrs.as_ptr()) };
        self.check(code, &args.join(" "))
    }

    pub fn set(&self, name: &str, value: &str) -> Result<(), String> {
        let (n, v) = (cstr(name)?, cstr(value)?);
        // SAFETY: どちらも NUL で終わる文字列
        let code = unsafe { (self.api.set_property_string)(self.h(), n.as_ptr(), v.as_ptr()) };
        self.check(code, name)
    }

    pub fn get(&self, name: &str) -> Option<String> {
        let n = cstr(name).ok()?;
        // SAFETY: 返った文字列は mpv_free で返す
        unsafe {
            let p = (self.api.get_property_string)(self.h(), n.as_ptr());
            if p.is_null() {
                return None;
            }
            let s = CStr::from_ptr(p).to_string_lossy().to_string();
            (self.api.free)(p as *mut c_void);
            Some(s)
        }
    }

    /// 映像を描いている先の窓
    pub fn parent(&self) -> isize {
        self.parent
    }

    pub fn get_f64(&self, name: &str) -> Option<f64> {
        self.get(name)?.parse().ok()
    }

    pub fn get_bool(&self, name: &str) -> Option<bool> {
        self.get(name).map(|v| v == "yes")
    }

    /// mpv の窓を、本体の WebView の窓の下へ送る（WebView は透明なので、映像の上に HTML が重なる）。
    /// mpv の窓は最初のファイルを開いてから少し遅れてできるので、できるまで呼び直す（できていれば true）
    pub fn lower_video_window(&mut self) -> bool {
        if self.lowered {
            return true;
        }
        let mut found: Vec<isize> = Vec::new();
        // SAFETY: コールバックはこの呼び出しの間だけ found を触る
        unsafe { EnumChildWindows(self.parent as HWND, Some(collect_mpv_windows), &mut found as *mut _ as LPARAM) };
        for hwnd in &found {
            // SAFETY: 列挙で得た、この処理が作った窓
            unsafe { SetWindowPos(*hwnd as HWND, HWND_BOTTOM, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE) };
        }
        self.lowered = !found.is_empty();
        self.lowered
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        // SAFETY: このハンドルを壊すのはここだけ
        unsafe { (self.api.terminate_destroy)(self.h()) };
    }
}

/// 親の窓の子のうち、mpv の窓（クラス名 "mpv"）を集める
unsafe extern "system" fn collect_mpv_windows(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let out = &mut *(lparam as *mut Vec<isize>);
    let mut buf = [0u16; 32];
    let len = GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32).max(0) as usize;
    if String::from_utf16_lossy(&buf[..len]) == "mpv" {
        out.push(hwnd as isize);
    }
    1
}
