//! Terminal — 终端流洗成纯文本
//!
//! 命令接在终端上（PTY / ConPTY）吐出的是终端流：ANSI 转义、CRLF、控制符都在
//! 里面。模型要的是文字，不是控制序列。两条使用路径共用这一份实现——PTY 与
//! 文本视图洗出来的字必须一样，否则同一条命令走两条路给出两种输出：
//! - PTY 路径分块到达：TerminalCleaner 跨块保留状态，边读边洗
//! - 后台命令的输出落盘是原始字节，进模型前（前台回传、通知尾部、task_output）
//!   用 TerminalCleaner::clean 整段洗一遍

/// 把终端流洗成纯文本：ANSI 转义（CSI / OSC / 其余两字节序列）整段丢掉，
/// C0/C1/DEL 控制符丢掉（制表符留着——它是排版而不是控制），CRLF 与单独的
/// CR 都归一成 LF。
///
/// 分块读到的东西会切断转义序列，也会切断多字节字符：状态机跨块保留，
/// 半截 UTF-8 尾巴留到下一块，不许把字符读坏
#[derive(Default)]
pub(crate) struct TerminalCleaner {
    /// 上一块末尾不完整的 UTF-8 尾部
    pending: Vec<u8>,
    mode: Mode,
    /// 上一个字符是 CR：紧跟的 LF 属于同一个换行
    after_cr: bool,
    out: String,
}

#[derive(Default, PartialEq)]
enum Mode {
    #[default]
    Normal,
    /// 刚读到 ESC
    Escape,
    /// CSI：参数与中间字节，直到 0x40..=0x7E 的终止字节
    Csi,
    /// OSC：内容直到 BEL 或 ESC \
    Osc,
    /// OSC 内容里读到 ESC，等一个反斜杠
    OscEscape,
}

impl TerminalCleaner {
    /// 一整段已经在手：洗一遍交回。分块到达的流用 push，状态跨块保留
    pub(crate) fn clean(text: &str) -> String {
        let mut cleaner = Self::default();
        cleaner.push(text.as_bytes())
    }

    pub(crate) fn push(&mut self, chunk: &[u8]) -> String {
        let mut bytes = std::mem::take(&mut self.pending);
        bytes.extend_from_slice(chunk);
        let (text, consumed) = decode_prefix(&bytes);
        self.pending = bytes[consumed..].to_vec();
        self.out.clear();
        for ch in text.chars() {
            self.feed(ch);
        }
        std::mem::take(&mut self.out)
    }

    fn feed(&mut self, ch: char) {
        match self.mode {
            Mode::Normal => {
                let was_cr = self.after_cr;
                self.after_cr = false;
                match ch {
                    '\u{1b}' => self.mode = Mode::Escape,
                    '\r' => {
                        self.out.push('\n');
                        self.after_cr = true;
                    }
                    '\n' => {
                        if !was_cr {
                            self.out.push('\n');
                        }
                    }
                    '\t' => self.out.push('\t'),
                    // C0（含 DEL）、C1 一律丢：它们是终端控制，不是内容
                    control if control.is_control() => {}
                    ch => self.out.push(ch),
                }
            }
            Mode::Escape => match ch {
                '[' => self.mode = Mode::Csi,
                ']' => self.mode = Mode::Osc,
                _ => self.mode = Mode::Normal,
            },
            Mode::Csi => {
                if ('\u{40}'..='\u{7e}').contains(&ch) {
                    self.mode = Mode::Normal;
                }
            }
            Mode::Osc => match ch {
                '\u{7}' => self.mode = Mode::Normal,
                '\u{1b}' => self.mode = Mode::OscEscape,
                _ => {}
            },
            Mode::OscEscape => match ch {
                '\\' => self.mode = Mode::Normal,
                // 裸 ESC 不终止 OSC，回到内容态继续找
                _ => self.mode = Mode::Osc,
            },
        }
    }
}

/// 按 UTF-8 边界切出发得出去的部分，返回（文本，已消费字节数）
fn decode_prefix(bytes: &[u8]) -> (String, usize) {
    match std::str::from_utf8(bytes) {
        Ok(text) => (text.to_string(), bytes.len()),
        Err(error) => {
            let valid = error.valid_up_to();
            (String::from_utf8_lossy(&bytes[..valid]).into_owned(), valid)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clean(chunks: &[&str]) -> String {
        let mut cleaner = TerminalCleaner::default();
        let mut out = String::new();
        for chunk in chunks {
            out.push_str(&cleaner.push(chunk.as_bytes()));
        }
        out
    }

    /// 颜色与光标控制不留在结果里：CSI 整段丢掉，正常文字原样留下
    #[test]
    fn csi_sequences_are_stripped() {
        assert_eq!(clean(&["\u{1b}[32mgreen\u{1b}[0m text"]), "green text");
        assert_eq!(clean(&["\u{1b}[2J\u{1b}[H"]), "");
    }

    /// OSC（终端标题、超链接）整段丢掉，BEL 与 ESC \ 两种终止符都认
    #[test]
    fn osc_sequences_are_stripped() {
        assert_eq!(clean(&["\u{1b}]0;title\u{7}kept"]), "kept");
        assert_eq!(clean(&["\u{1b}]8;;http://x\u{1b}\\link"]), "link");
    }

    /// 终端换行是 CRLF：归一成 LF；单独的 CR（回到行首）也当换行
    #[test]
    fn carriage_returns_become_newlines() {
        assert_eq!(clean(&["a\r\nb"]), "a\nb");
        assert_eq!(clean(&["a\rb"]), "a\nb");
    }

    /// 控制符丢掉，制表符留着（排版），中文不被削
    #[test]
    fn control_characters_are_dropped_and_text_survives() {
        assert_eq!(clean(&["a\u{7}b\u{0}c\tD"]), "abc\tD");
        assert_eq!(clean(&["中文\u{1b}[1m粗体"]), "中文粗体");
    }

    /// 转义序列与多字节字符都可能被块边界切断：状态跨块保留
    #[test]
    fn sequences_split_across_chunks_still_parse() {
        assert_eq!(clean(&["\u{1b}[3", "2mred"]), "red");
        assert_eq!(clean(&["中", "文"]), "中文");
        // 半个字不能当成坏字符吐出来
        let bytes = "字".as_bytes();
        let mut cleaner = TerminalCleaner::default();
        let head = cleaner.push(&bytes[..2]);
        let tail = cleaner.push(&bytes[2..]);
        assert_eq!(format!("{head}{tail}"), "字");
    }

    /// 一整段在手时的入口与分块洗出来的结果一致：没有控制序列的文本原样通过
    #[test]
    fn whole_text_entry_matches_the_streaming_result() {
        let raw = "\u{1b}[31mred\u{1b}[0m\n\u{1b}]0;title\u{7}plain\r\n";
        assert_eq!(TerminalCleaner::clean(raw), "red\nplain\n");
        assert_eq!(
            TerminalCleaner::clean("already plain\ttext"),
            "already plain\ttext"
        );
    }
}
