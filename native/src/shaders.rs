// アップスケーラー（mpv の `glsl-shaders`。T357）の選択肢を組み立てる。
//
// 選択肢は 2 種類:
//   - 同梱のプリセット（Extension の `shaders/` の中。Anime4K・ArtCNN。どれも MIT）
//   - 利用者が取り込んだもの。設定の「参照…」で選んだ `.glsl` を、Extension のデータの置き場
//     （`<プロファイル>/ext-data/player-mpv/shaders/`。Extension を入れ直しても残る）に写したもの。
//     1 回に選んだファイルが 1 つのフォルダになり、1 つの選択肢になる（いくつか選べば、名前の順に重ねてかける）
//
// 選ばれた ID から実際のファイルを引くときも、ID をパスとしてつながず、この一覧から探す
// （設定に書かれた値で、置き場の外のファイルを読ませないため）

use std::path::{Path, PathBuf};

/// 利用者のフォルダの選択肢の ID の頭
pub const USER_PREFIX: &str = "user:";

/// 同梱のプリセット（ID・表示名・Extension の `shaders/` からのパス）。
/// Anime4K は作者が勧める「Mode A」の組み合わせ（https://github.com/bloc97/Anime4K の GLSL の手引き）。
/// HQ は RTX 30 系以上向け、Fast はそれより軽い組み合わせ
const BUILTIN: &[(&str, &str, &[&str])] = &[
    (
        "anime4k-hq",
        "Anime4K (HQ)",
        &[
            "anime4k/Anime4K_Clamp_Highlights.glsl",
            "anime4k/Anime4K_Restore_CNN_VL.glsl",
            "anime4k/Anime4K_Upscale_CNN_x2_VL.glsl",
            "anime4k/Anime4K_AutoDownscalePre_x2.glsl",
            "anime4k/Anime4K_AutoDownscalePre_x4.glsl",
            "anime4k/Anime4K_Upscale_CNN_x2_M.glsl",
        ],
    ),
    (
        "anime4k-fast",
        "Anime4K (Fast)",
        &[
            "anime4k/Anime4K_Clamp_Highlights.glsl",
            "anime4k/Anime4K_Restore_CNN_M.glsl",
            "anime4k/Anime4K_Upscale_CNN_x2_M.glsl",
            "anime4k/Anime4K_AutoDownscalePre_x2.glsl",
            "anime4k/Anime4K_AutoDownscalePre_x4.glsl",
            "anime4k/Anime4K_Upscale_CNN_x2_S.glsl",
        ],
    ),
    ("artcnn", "ArtCNN", &["artcnn/ArtCNN_C4F16.glsl"]),
];

/// 選択肢の既定（設定に値が無いとき）
pub const DEFAULT_PRESET: &str = "anime4k-hq";

/// 取り込める 1 つのシェーダーの大きさの上限（同梱の中で大きい ArtCNN の C4F32 でも約 0.8MB）
const MAX_IMPORT_BYTES: u64 = 8 * 1024 * 1024;

/// 1 つの処理（`//!HOOK` から次の `//!HOOK` まで）の大きさの上限（文字数）。
/// この再生方式（Direct3D 11）は処理ごとにシェーダーを変換するので、大きい処理は時間が急に延びる。
/// 測った値（RTX 4070 SUPER）: 約 13KB（FSRCNNX・Anime4K）は 1〜3 秒、約 39KB（同梱の ArtCNN の C4F16）は初回 18 秒、
/// 約 147KB（ArtCNN の C4F32）は 9 分たっても映像が出ず、その間 mpv は応答しない（閉じることもできない）
const MAX_PASS_CHARS: usize = 64 * 1024;

/// いちばん大きい処理の大きさ（文字数）
fn largest_pass(text: &str) -> usize {
    text.split("//!HOOK").skip(1).map(str::len).max().unwrap_or(0)
}

/// 重すぎて開けないシェーダーなら、その理由。読めなければ（ほかの確かめに任せて）None
fn too_heavy(file: &Path) -> Option<String> {
    let text = std::fs::read_to_string(file).ok()?;
    let pass = largest_pass(&text);
    (pass > MAX_PASS_CHARS).then(|| {
        format!(
            "重すぎて使えません（1 つの処理が {}KB。{}KB まで。読み込みに何分もかかり、その間は再生も閉じることもできません）: {}",
            pass / 1024,
            MAX_PASS_CHARS / 1024,
            file.display()
        )
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preset {
    pub id: String,
    pub label: String,
    pub files: Vec<PathBuf>,
    /// 利用者が取り込んだもの（設定の「削除」で消せる）
    pub removable: bool,
}

/// 選べるものの一覧。`ext_dir` は Extension のフォルダ（同梱のシェーダーの元）、`user_dir` は利用者のフォルダ（無ければ None）
pub fn list(ext_dir: Option<&Path>, user_dir: Option<&Path>) -> Vec<Preset> {
    let mut out = Vec::new();
    if let Some(dir) = ext_dir {
        for (id, label, files) in BUILTIN {
            out.push(Preset {
                id: (*id).to_string(),
                label: (*label).to_string(),
                files: files.iter().map(|f| dir.join("shaders").join(f)).collect(),
                removable: false,
            });
        }
    }
    if let Some(dir) = user_dir {
        out.extend(user_presets(dir));
    }
    out
}

/// ID から、かけるファイルを引く。見つからない・ファイルが欠けていればエラー（かけずに再生を続ける）
pub fn resolve(id: &str, ext_dir: Option<&Path>, user_dir: Option<&Path>) -> Result<Vec<PathBuf>, String> {
    let preset = list(ext_dir, user_dir).into_iter().find(|p| p.id == id).ok_or_else(|| format!("シェーダーが見つかりません: {id}"))?;
    if let Some(missing) = preset.files.iter().find(|f| !f.is_file()) {
        return Err(format!("シェーダーのファイルがありません: {}", missing.display()));
    }
    // 上限を設ける前に取り込んだものも、かけずに再生する（かけると mpv が固まる）
    if preset.removable {
        if let Some(reason) = preset.files.iter().find_map(|f| too_heavy(f)) {
            return Err(reason);
        }
    }
    Ok(preset.files)
}

fn is_glsl(path: &Path) -> bool {
    path.is_file() && path.extension().is_some_and(|e| e.eq_ignore_ascii_case("glsl"))
}

/// 名前の順に並べた、フォルダの直下の項目
fn sorted_entries(dir: &Path) -> Vec<PathBuf> {
    let Ok(read) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut entries: Vec<PathBuf> = read.filter_map(|e| e.ok().map(|e| e.path())).collect();
    entries.sort_by_key(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default());
    entries
}

/// 取り込んだものの選択肢。置き場の直下のフォルダ 1 つが 1 つ（中の `.glsl` を名前の順に重ねる。空のフォルダは出さない）
fn user_presets(dir: &Path) -> Vec<Preset> {
    let mut out = Vec::new();
    for path in sorted_entries(dir) {
        if !path.is_dir() {
            continue;
        }
        let Some(name) = path.file_name().map(|n| n.to_string_lossy().to_string()) else { continue };
        let files: Vec<PathBuf> = sorted_entries(&path).into_iter().filter(|p| is_glsl(p)).collect();
        if !files.is_empty() {
            out.push(Preset { id: format!("{USER_PREFIX}{name}"), label: name, files, removable: true });
        }
    }
    out
}

/// フォルダの名前に使えない文字を外す（Windows で使えない文字・制御文字。末尾の点と空白も）
fn folder_name(stem: &str) -> String {
    let cleaned: String = stem.chars().map(|c| if c.is_control() || "\\/:*?\"<>|".contains(c) { '_' } else { c }).take(60).collect();
    let trimmed = cleaned.trim().trim_end_matches(['.', ' ']).to_string();
    if trimmed.is_empty() { "shader".to_string() } else { trimmed }
}

/// 選ばれたファイルを置き場に写し、1 つの選択肢にする。返すのは選択肢の ID。
/// 名前は最初のファイルの名前から付け、同じ名前があれば「(2)」などを付ける
pub fn import(user_dir: &Path, paths: &[PathBuf]) -> Result<String, String> {
    if paths.is_empty() {
        return Err("ファイルが選ばれていません".to_string());
    }
    let mut files: Vec<PathBuf> = paths.to_vec();
    files.sort_by_key(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default());
    for file in &files {
        if !is_glsl(file) {
            return Err(format!("mpv のシェーダー（.glsl）ではありません: {}", file.display()));
        }
        let size = std::fs::metadata(file).map_err(|e| format!("{}: {e}", file.display()))?.len();
        if size > MAX_IMPORT_BYTES {
            return Err(format!("大きすぎます（8MB まで）: {}", file.display()));
        }
        if let Some(reason) = too_heavy(file) {
            return Err(reason);
        }
    }
    let base = folder_name(&files[0].file_stem().map(|n| n.to_string_lossy().to_string()).unwrap_or_default());
    std::fs::create_dir_all(user_dir).map_err(|e| format!("置き場を作れませんでした: {e}"))?;
    let mut name = base.clone();
    let mut n = 2;
    while user_dir.join(&name).exists() {
        name = format!("{base} ({n})");
        n += 1;
    }
    let dest = user_dir.join(&name);
    std::fs::create_dir(&dest).map_err(|e| format!("置き場を作れませんでした: {e}"))?;
    let copied = files.iter().enumerate().try_for_each(|(i, file)| {
        // 別のフォルダから同じ名前のファイルを選んだときも上書きしないよう、番号を頭に付けて名前の順を保つ
        let file_name = file.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let target = dest.join(format!("{:02}_{file_name}", i + 1));
        std::fs::copy(file, &target).map(|_| ()).map_err(|e| format!("{}: {e}", file.display()))
    });
    if let Err(e) = copied {
        let _ = std::fs::remove_dir_all(&dest);
        return Err(format!("写せませんでした: {e}"));
    }
    Ok(format!("{USER_PREFIX}{name}"))
}

/// 取り込んだものを消す（置き場の中のそのフォルダごと）。同梱のものや一覧に無い ID は断る
pub fn remove(user_dir: &Path, id: &str) -> Result<(), String> {
    let preset = user_presets(user_dir).into_iter().find(|p| p.id == id).ok_or_else(|| format!("消せる候補ではありません: {id}"))?;
    let folder = preset.files.first().and_then(|f| f.parent()).ok_or("フォルダが分かりません")?;
    // 一覧は置き場の直下のフォルダから作っているが、念のため置き場の直下であることを確かめてから消す
    if folder.parent() != Some(user_dir) {
        return Err("置き場の外は消しません".to_string());
    }
    std::fs::remove_dir_all(folder).map_err(|e| format!("消せませんでした: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("player-mpv-shaders-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(path: &Path) {
        std::fs::write(path, "//!HOOK MAIN\n").unwrap();
    }

    #[test]
    fn import_copies_into_one_preset() {
        let src = temp_dir("src");
        let dir = temp_dir("user");
        write(&src.join("b_up.glsl"));
        write(&src.join("a_restore.glsl"));
        let id = import(&dir, &[src.join("b_up.glsl"), src.join("a_restore.glsl")]).unwrap();
        assert_eq!(id, "user:a_restore");
        // 同じ名前でもう一度取り込むと別の選択肢になる
        assert_eq!(import(&dir, &[src.join("a_restore.glsl")]).unwrap(), "user:a_restore (2)");
        let presets = user_presets(&dir);
        assert_eq!(presets.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), ["user:a_restore", "user:a_restore (2)"]);
        assert!(presets.iter().all(|p| p.removable));
        let names: Vec<String> = presets[0].files.iter().map(|f| f.file_name().unwrap().to_string_lossy().to_string()).collect();
        assert_eq!(names, ["01_a_restore.glsl", "02_b_up.glsl"]);
        // 元のファイルは残る
        assert!(src.join("a_restore.glsl").is_file());
        let _ = std::fs::remove_dir_all(&src);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn import_refuses_other_files() {
        let src = temp_dir("bad");
        let dir = temp_dir("user-bad");
        std::fs::write(src.join("x.txt"), "").unwrap();
        assert!(import(&dir, &[src.join("x.txt")]).is_err());
        assert!(import(&dir, &[]).is_err());
        assert!(user_presets(&dir).is_empty());
        let _ = std::fs::remove_dir_all(&src);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn import_refuses_heavy_shaders() {
        let src = temp_dir("heavy");
        let dir = temp_dir("user-heavy");
        // 1 つの処理が上限を超えるもの（ArtCNN の C4F32 は約 147KB）
        let heavy = format!("//!HOOK MAIN
//!DESC light

//!HOOK MAIN
{}
", "x".repeat(MAX_PASS_CHARS + 1));
        std::fs::write(src.join("heavy.glsl"), &heavy).unwrap();
        let err = import(&dir, &[src.join("heavy.glsl")]).unwrap_err();
        assert!(err.contains("重すぎて"), "{err}");
        assert!(user_presets(&dir).is_empty());
        // 上限より前に取り込まれていたものは、かけずに再生する（resolve がエラー）
        let old = dir.join("heavy");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("01_heavy.glsl"), &heavy).unwrap();
        assert!(resolve("user:heavy", None, Some(&dir)).is_err());
        // 処理の数が多くても、1 つずつが小さければ通る
        let many = "//!HOOK MAIN
x
".repeat(200);
        std::fs::write(src.join("many.glsl"), many).unwrap();
        assert!(import(&dir, &[src.join("many.glsl")]).is_ok());
        let _ = std::fs::remove_dir_all(&src);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn largest_pass_counts_each_hook() {
        assert_eq!(largest_pass("// header
"), 0);
        assert_eq!(largest_pass("//!HOOK A
ab//!HOOK B
abcdef"), " B
abcdef".len());
    }

    #[test]
    fn remove_only_imported() {
        let src = temp_dir("rm-src");
        let dir = temp_dir("rm-user");
        write(&src.join("x.glsl"));
        let id = import(&dir, &[src.join("x.glsl")]).unwrap();
        assert_eq!(resolve(&id, None, Some(&dir)).unwrap().len(), 1);
        // 一覧に無いもの・外を指すものは消さない
        assert!(remove(&dir, "anime4k-hq").is_err());
        assert!(remove(&dir, "user:..").is_err());
        assert!(resolve("user:../x", None, Some(&dir)).is_err());
        remove(&dir, &id).unwrap();
        assert!(user_presets(&dir).is_empty());
        assert!(src.join("x.glsl").is_file());
        let _ = std::fs::remove_dir_all(&src);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn folder_name_is_safe() {
        assert_eq!(folder_name("a:b/c"), "a_b_c");
        assert_eq!(folder_name("  "), "shader");
        assert_eq!(folder_name("name. "), "name");
    }

    #[test]
    fn builtin_reports_missing_files() {
        let dir = temp_dir("builtin");
        let err = resolve("artcnn", Some(&dir), None).unwrap_err();
        assert!(err.contains("ArtCNN_C4F16.glsl"), "{err}");
        let ids: Vec<String> = list(Some(&dir), None).into_iter().map(|p| p.id).collect();
        assert_eq!(ids, ["anime4k-hq", "anime4k-fast", "artcnn"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
