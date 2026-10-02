//! 危险路径保护 — bypass-immune 核心
//!
//! 照搬 Claude Code filesystem.ts。所有检查对 Bypass 模式免疫：
//! 无论什么规则状态，命中危险路径仍由调用方返回 Ask。
//!
//! 防御层次（检查顺序对应 checkPathSafetyForAutoEdit）：
//! 1. Windows 可疑模式（UNC / 长前缀 / ADS / 8.3 短名 / 尾点尾空格 / DOS 设备 / 三点）
//! 2. 危险目录段（.git / .vscode / .idea / .wem）
//! 3. 危险文件名（wem.json / shell rc / .gitconfig / .mcp.json）
//!
//! 不变量：所有路径比较前大小写归一化（防 .WEM/.Git 绕过 macOS/Windows
//! 大小写不敏感 FS）；同时检查原始路径与 canonicalize 解析路径（防 symlink 绕过）。

use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

use regex::Regex;

/// 危险文件 — 可用于代码执行或数据外泄，bypass-immune
///
/// wem.json 为 Wem 独有：含 [agent] api_key（GLM key），是最高敏感文件。
pub const DANGEROUS_FILES: &[&str] = &[
    wem_protocol::paths::CONFIG_FILE_NAME, // ⭐ Wem 独有：含 API key
    ".gitconfig",
    ".gitmodules",
    ".bashrc",
    ".bash_profile",
    ".zshrc",
    ".zprofile",
    ".profile",
    ".ripgreprc",
    ".mcp.json",
    // 凭据类（3.2：密钥进上下文会随会话落盘）
    ".netrc",
    ".npmrc",
    ".pypirc",
    ".envrc",
];

/// 危险文件名通配 — 前缀（.env / .env.local / id_rsa / id_rsa.pub 等族）
const DANGEROUS_FILE_PREFIXES: &[&str] = &[".env", "id_rsa", "id_ed25519", "id_ecdsa"];

/// 危险文件名通配 — 后缀（私钥与证书容器）
const DANGEROUS_FILE_SUFFIXES: &[&str] = &[".pem", ".key", ".p12", ".pfx"];

/// 危险目录 — 含敏感配置或可执行扩展，bypass-immune
///
/// .wem 替换 Claude Code 的 .claude（Wem 配置目录，含 permissions/commands/hooks/skills）；
/// .ssh/.aws/.gnupg 为凭据目录（3.2）。
pub const DANGEROUS_DIRECTORIES: &[&str] = &[
    ".git",
    ".vscode",
    ".idea",
    ".wem", // ⭐ Wem 配置目录
    ".ssh",
    ".aws",
    ".gnupg",
];

/// 大小写归一化（大小写不敏感 FS 防绕过）
///
/// 对照 normalizeCaseForComparison：macOS/Windows 上 .cLauDe/Settings.json
/// 可绕过 endsWith 检查，一律小写化。
fn normalize_case(s: &str) -> String {
    s.to_ascii_lowercase()
}

// ─── Windows 可疑模式（编译一次）──────────────────────────────

struct WindowsPatterns {
    short_name: Regex,         // 8.3 短名 GIT~1
    trailing_dot_space: Regex, // 尾点 / 尾空格 .git.
    dos_device: Regex,         // DOS 设备名 .git.CON
    triple_dot: Regex,         // 连续三点 .../file
}

fn windows_patterns() -> &'static WindowsPatterns {
    static PATTERNS: OnceLock<WindowsPatterns> = OnceLock::new();
    PATTERNS.get_or_init(|| WindowsPatterns {
        short_name: Regex::new(r"~\d").unwrap(),
        trailing_dot_space: Regex::new(r"[.\s]+$").unwrap(),
        dos_device: Regex::new(r"(?i)\.(CON|PRN|AUX|NUL|COM[1-9]|LPT[1-9])$").unwrap(),
        triple_dot: Regex::new(r"(^|/|\\)\.{3,}(/|\\|$)").unwrap(),
    })
}

/// Windows 可疑路径模式检测（跨平台：NTFS 可经 ntfs-3g 挂载到任意 OS）
///
/// 对照 hasSuspiciousWindowsPathPattern。采用"检测而非规范化"策略，
/// 避免文件系统依赖与 TOCTOU 竞态（见 filesystem.ts 注释）。
fn has_suspicious_windows_pattern(path: &str) -> bool {
    // UNC 路径（\\ 或 // 开头）— 网络资源 / 凭据泄露
    if path.starts_with("\\\\") || path.starts_with("//") {
        return true;
    }
    // 长路径前缀（\\?\ / \\.\ / //?\ / //.\）— 绕过规范
    if path.starts_with("\\\\?\\")
        || path.starts_with("\\\\.\\")
        || path.starts_with("//?/")
        || path.starts_with("//./")
    {
        return true;
    }
    let p = windows_patterns();
    if p.short_name.is_match(path) {
        return true;
    }
    if p.trailing_dot_space.is_match(path) {
        return true;
    }
    if p.dos_device.is_match(path) {
        return true;
    }
    if p.triple_dot.is_match(path) {
        return true;
    }
    // NTFS 备用数据流（位置 2 后的冒号，跳过盘符 C:）— 仅 Windows 解析冒号语法
    if cfg!(windows) {
        let bytes = path.as_bytes();
        if bytes.len() > 2 && bytes[2..].contains(&b':') {
            return true;
        }
    }
    false
}

/// 路径是否命中危险目录段（任一路径段等于危险目录名，大小写归一）
///
/// 对照 isDangerousFilePathToAutoEdit 的目录段扫描。
fn is_in_dangerous_directory(path: &Path) -> bool {
    for comp in path.components() {
        if let Component::Normal(name) = comp {
            let name_lower = normalize_case(&name.to_string_lossy());
            if DANGEROUS_DIRECTORIES
                .iter()
                .any(|d| normalize_case(d) == name_lower)
            {
                return true;
            }
        }
    }
    false
}

/// 路径文件名是否为危险文件（大小写归一）：精确名单 + 前缀族 + 后缀族
fn is_dangerous_file_name(path: &Path) -> bool {
    let Some(fname) = path.file_name() else {
        return false;
    };
    let fname_lower = normalize_case(&fname.to_string_lossy());
    DANGEROUS_FILES
        .iter()
        .any(|f| normalize_case(f) == fname_lower)
        || DANGEROUS_FILE_PREFIXES.iter().any(|p| {
            fname_lower == *p || fname_lower.starts_with(&format!("{p}."))
        })
        || DANGEROUS_FILE_SUFFIXES
            .iter()
            .any(|s| fname_lower.ends_with(s))
}

/// 待检查路径集合：原始路径 + 符号链接解析路径
///
/// 对照 getPathsForPermissionCheck：canonicalize 失败（文件不存在等）则仅用原始路径。
fn paths_to_check(path: &Path) -> Vec<PathBuf> {
    let mut v = vec![path.to_path_buf()];
    if let Ok(resolved) = path.canonicalize()
        && resolved != path {
            // Windows canonicalize 自动加 \\?\ 长路径前缀（正常行为，非攻击），
            // strip 后再检查（用户手动输入 \\?\ 仍由上面的原始 path 捕获）
            let s = resolved.to_string_lossy().into_owned();
            let stripped = s
                .strip_prefix(r"\\?\")
                .or_else(|| s.strip_prefix(r"\\.\"))
                .map(PathBuf::from)
                .unwrap_or(resolved);
            v.push(stripped);
        }
    v
}

/// 综合安全检查 — bypass-immune
///
/// 返回 None = 安全；Some(reason) = 危险（调用方应返回 Ask，
/// 即使处于 Bypass 模式）。
///
/// 对照 checkPathSafetyForAutoEdit。
pub fn check_path_safety(path: &Path) -> Option<&'static str> {
    for p in paths_to_check(path) {
        let s = p.to_string_lossy();
        if has_suspicious_windows_pattern(&s) {
            return Some(
                "path contains a suspicious pattern (UNC/8.3/ADS/trailing-dot) requiring manual approval",
            );
        }
        if is_in_dangerous_directory(&p) {
            return Some("path is inside a sensitive directory (.git/.vscode/.idea/.wem)");
        }
        if is_dangerous_file_name(&p) {
            return Some("path targets a sensitive file (wem.json/shell config/.mcp.json)");
        }
    }
    None
}

/// 路径是否含遍历序列（..）— 对照 containsPathTraversal
pub fn contains_path_traversal(path: &str) -> bool {
    Path::new(path)
        .components()
        .any(|c| matches!(c, Component::ParentDir))
}
