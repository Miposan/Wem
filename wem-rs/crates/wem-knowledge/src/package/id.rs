//! 文档和块的 ID。
//!
//! 形如 20261123120000-k3v9q2m：创建时间精确到秒，后面是七个随机字符。时间在前，
//! 所以按字典序排就是按创建先后排。随机部分让不同的设备各建各的也不会撞，
//! 同一秒里建多少个都不需要计数器。
//!
//! 时间记的是 UTC，用户看到的创建时间由界面换算成本地时间。
//! 时间取的是本机的时钟。时钟往回拨的时候，新建的 ID 会排到前面，只影响排序。

use time::OffsetDateTime;

/// 随机部分的字符表。三十六个字符，不区分大小写。
const ALPHABET: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";

/// 随机部分有几个字符。
const RANDOM_LEN: usize = 7;

/// 新建一个 ID，时间是现在。
pub fn new_id() -> String {
    id_at(OffsetDateTime::now_utc())
}

/// 按给定的时间生成一个 ID。时间由调用方给，测试靠它钉住格式。
pub fn id_at(at: OffsetDateTime) -> String {
    // 取不到系统随机数时没有合理的退路：ID 撞了，后写的内容会静默覆盖先写的
    let mut random = getrandom::u64().expect("系统随机数不可用");
    let tail: String = (0..RANDOM_LEN)
        .map(|_| {
            let character = ALPHABET[(random % ALPHABET.len() as u64) as usize] as char;
            random /= ALPHABET.len() as u64;
            character
        })
        .collect();
    format!(
        "{:04}{:02}{:02}{:02}{:02}{:02}-{tail}",
        at.year(),
        at.month() as u8,
        at.day(),
        at.hour(),
        at.minute(),
        at.second(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(unix_seconds: i64) -> OffsetDateTime {
        OffsetDateTime::from_unix_timestamp(unix_seconds).unwrap()
    }

    #[test]
    fn an_id_is_utc_time_then_seven_characters() {
        // 2023-11-14 22:13:20 是 UTC 时间，不是任何一个本地时区的时间
        let id = id_at(at(1_700_000_000));
        let (time, random) = id.split_once('-').unwrap();
        assert_eq!(time, "20231114221320");
        assert_eq!(random.len(), 7);
        assert!(random.bytes().all(|byte| ALPHABET.contains(&byte)));
        assert_eq!(id.len(), 22);
    }

    #[test]
    fn the_epoch_starts_the_sequence() {
        let id = id_at(at(0));
        assert!(id.starts_with("19700101000000-"));
    }

    #[test]
    fn ids_made_in_the_same_second_do_not_collide() {
        let ids: Vec<String> = (0..1000).map(|_| id_at(at(1_700_000_000))).collect();
        let distinct: std::collections::BTreeSet<String> = ids.into_iter().collect();
        assert_eq!(distinct.len(), 1000);
    }

    #[test]
    fn later_ids_sort_after_earlier_ones() {
        let earlier = id_at(at(1_700_000_000));
        let later = id_at(at(1_700_000_001));
        assert!(earlier < later);
    }

    #[test]
    fn a_new_id_matches_the_format() {
        let id = new_id();
        let (time, random) = id.split_once('-').unwrap();
        assert_eq!(time.len(), 14, "时间占十四位数字");
        assert!(time.bytes().all(|byte| byte.is_ascii_digit()));
        assert_eq!(random.len(), 7);
    }
}
