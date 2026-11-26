//! 从消息文本拆出 @图片路径 附件引用（TUI 的多模态入口）。

/// 从消息文本拆出 @图片路径 附件引用（TUI 的多模态入口）：@ 开头、路径存在
/// 且扩展名是图片的 token 取出为附件，其余文本原样保留（行结构不失）
pub fn split_image_refs(text: &str, working_dir: &std::path::Path) -> (String, Vec<String>) {
    let mut kept_lines: Vec<String> = Vec::new();
    let mut attachments: Vec<String> = Vec::new();
    for line in text.split('\n') {
        let mut kept: Vec<&str> = Vec::new();
        for token in line.split_whitespace() {
            let took = token.strip_prefix('@').is_some_and(|p| {
                let path = if std::path::Path::new(p).is_absolute() {
                    std::path::PathBuf::from(p)
                } else {
                    working_dir.join(p)
                };
                let s = path.to_string_lossy();
                if wem_protocol::agent::message::ContentBlock::image_media_type(&s).is_some()
                    && path.is_file()
                {
                    attachments.push(s.into_owned());
                    true
                } else {
                    false
                }
            });
            if !took {
                kept.push(token);
            }
        }
        kept_lines.push(kept.join(" "));
    }
    (kept_lines.join("\n"), attachments)
}

#[cfg(test)]
mod split_refs_tests {
    use super::split_image_refs;

    /// @图片路径 拆为附件（存在且扩展名合法）；@非图片 与普通文本原样保留；
    /// 行结构不失
    #[test]
    fn splits_image_refs_only() {
        let dir = std::env::temp_dir().join(format!("wem_split_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("shot.png"), b"x").unwrap();
        std::fs::write(dir.join("notes.txt"), b"x").unwrap();

        let (text, atts) =
            split_image_refs("看这张 @shot.png 是报错\n第二行 @notes.txt 保留", &dir);
        assert_eq!(atts.len(), 1, "@图片被拆出");
        assert!(atts[0].ends_with("shot.png"));
        assert!(text.contains("看这张 是报错"), "路径 token 移除: {text:?}");
        assert!(text.contains("@notes.txt"), "非图片 @ 引用保留");
        assert!(text.contains('\n'), "行结构保留");

        // 不存在的图片路径不拆（用户可能只是在写路径）
        let (text, atts) = split_image_refs("@missing.png", &dir);
        assert!(atts.is_empty());
        assert_eq!(text, "@missing.png");

        std::fs::remove_dir_all(&dir).ok();
    }
}
