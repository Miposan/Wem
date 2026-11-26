//! 清单翻页：四种 */list 共用
//!
//! MCP 的清单方法都用 nextCursor 分页，一次只回一页。翻页要跟着走到没有
//! nextCursor，同时必须有一个止步的界：cursor 是对端给的，对端可以永远给下去
//! （实现有 bug，或者故意），客户端逐个跟下去就没有尽头。

use std::collections::HashSet;
use std::future::Future;

/// 一次清单最多翻多少页。防的是 server 一直回 nextCursor：没有这个界，
/// 一次 tools/list 能被对端拖成无穷次往返，「对齐」与「清单刷新」永远不结束，
/// 而它俩正被 daemon 启动和设置页保存等着。
///
/// 取 100 的依据：正常清单是几十到几百条，一页几十条，两三页就到底；100 页
/// 已经是「这东西不对劲」的量级。codex 的 MAX_MCP_CATALOG_PAGES 同取 100
const MAX_PAGES: usize = 100;

/// 把一页页清单拼成一份。fetch 拿到上一个 cursor（首页是 None），回这一页的
/// 条目与下一个 cursor；走到没有 cursor 就算完。
///
/// 同一个 cursor 出现第二次也算完：那是对端在绕圈，再翻下去只是把上界耗光
pub(super) async fn collect<T, F, Fut>(method: &str, mut fetch: F) -> Result<Vec<T>, String>
where
    F: FnMut(Option<String>) -> Fut,
    Fut: Future<Output = Result<(Vec<T>, Option<String>), String>>,
{
    let mut items = Vec::new();
    let mut cursor = None;
    let mut seen = HashSet::new();
    for _ in 0..MAX_PAGES {
        let (page, next_cursor) = fetch(cursor.clone()).await?;
        items.extend(page);
        let Some(next_cursor) = next_cursor else {
            return Ok(items);
        };
        if !seen.insert(next_cursor.clone()) {
            return Err(format!(
                "{method} 回的 nextCursor（{next_cursor}）与之前重复，翻页到此为止"
            ));
        }
        cursor = Some(next_cursor);
    }
    Err(format!(
        "{method} 翻了 {MAX_PAGES} 页还没到底：server 一直在回 nextCursor，翻页到此为止"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 按预置的页表回话的 server：一页一条，cursor 就是序号
    async fn collect_pages(
        pages: Vec<(&'static str, Option<&'static str>)>,
    ) -> Result<Vec<String>, String> {
        let mut index = 0;
        collect("test/list", move |_cursor| {
            let (item, next) = pages[index];
            index += 1;
            async move { Ok((vec![item.to_string()], next.map(str::to_string))) }
        })
        .await
    }

    #[tokio::test]
    async fn pages_are_combined_until_the_last_cursor() {
        assert_eq!(
            collect_pages(vec![("a", Some("1")), ("b", Some("2")), ("c", None)]).await,
            Ok(vec!["a".to_string(), "b".to_string(), "c".to_string()])
        );
    }

    /// 一直回 nextCursor 的 server：翻到上界就收手，并把原因交出去
    #[tokio::test]
    async fn an_endless_cursor_stops_at_the_page_cap() {
        let mut page = 0;
        let error = collect("test/list", move |_cursor| {
            page += 1;
            let next = format!("cursor-{page}");
            async move { Ok((vec![page], Some(next))) }
        })
        .await
        .expect_err("永远回 cursor 的 server 必须被上界截住");

        assert_eq!(
            error,
            "test/list 翻了 100 页还没到底：server 一直在回 nextCursor，翻页到此为止".to_string()
        );
    }

    /// 回同一个 cursor：不必等上界，认出来就收手（对端在绕圈）
    #[tokio::test]
    async fn a_repeated_cursor_stops_early() {
        let mut calls = 0;
        let error = collect("test/list", move |_cursor| {
            calls += 1;
            async move { Ok((vec![calls], Some("same".to_string()))) }
        })
        .await
        .expect_err("重复的 cursor 必须被认出来");

        assert_eq!(
            error,
            "test/list 回的 nextCursor（same）与之前重复，翻页到此为止".to_string()
        );
    }
}
