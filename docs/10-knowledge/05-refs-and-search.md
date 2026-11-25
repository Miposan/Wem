# 引用与搜索

你在一篇笔记里写下「见 [存储篇](wem://doc/20261123090000-x7y8z9w)」，过了些日子想不起来还有哪些笔记提到过它。另一些时候你只记得一个词，要找出它出现在哪几段里。前一件事靠引用的记录，后一件事靠全文的索引。两者都从文档包里算出来，存在索引里。索引是一个查询结构，删掉它重新扫一遍空间就能算回来。它们现在能查到什么程度？

## 一、引用的来源和记录

引用从两个地方抽出来，代码在 `wem-knowledge/src/index/rows.rs` 的 `walk`。

第一个地方是块的 `ref` 字段。`reference_of` 按块类型定它指的是什么。`image`、`audio`、`video`、`file` 指向资源，`document_ref` 指向文档。`embed` 的 `ref` 带 `wem://` 就按地址算，不带协议就当块 ID，别的外部地址不进索引。`iframe` 指向外部网页，不进索引。

第二个地方是文本块的正文。`BlockType::is_text` 认标题、表格、段落、列表项、提示块五种，`links` 用 pulldown_cmark 解析它们的 `content`，取链接和图片的目标。`parse_target` 只认 `wem://doc/<id>`、`wem://block/<id>`、`wem://asset/<id>` 三种地址，其余链接丢掉。代码块和公式块不在文本块里，正文既不进全文索引，也不抽链接。

`rows.rs` 的测试里有一篇样例，段落 `p1` 的正文是这样，资源的哈希略去：

```
见 [存储篇](wem://doc/d2) 和 [这一段](wem://block/h1)，图见 ![示意图](wem://asset/<哈希>)，还有 [外链](https://example.com)。
```

同一篇里还有一个 `image` 块 `a1`，`ref` 是那张图的哈希；一个 `document_ref` 块 `r1`，`ref` 是 `d9`；一个代码块 `c1`，正文里写着 `[假的链接](wem://doc/nope)`。抽出来的引用行是五条：`p1` 指向文档 `d2`、块 `h1` 和那张图，`a1` 指向那张图，`r1` 指向文档 `d9`。外链不进索引，代码块里的链接一条也不抽。

索引里记的是 `RefRow`：`target`、`kind`、`from`。`kind` 是 `doc`、`block`、`asset` 之一，`from` 是发起引用的块。写进 `wem-knowledge/src/index/schema.rs` 的 `index_refs` 表时多一列 `doc_id`，是发起引用的块所在的文档，删一篇文档时它的引用行一起删。表在 `(target_id, kind)` 上有索引，按目标查不用扫全表。

索引里没有记的：链接的文字，链接在正文里的位置，发起引用的块的内容，目标存不存在。指向一篇已经删掉的文档的链接，和别的链接一样记着。

索引里其余的行也只记定位和结构，不记正文。`index_blocks` 每个块一行，记 `block_id`、`doc_id`、`parent_id`、阅读顺序 `df`、深度 `depth`、`block_type`、属性 `props`。`index_docs` 每篇一行，记路径、标题、正文哈希、时间、大小、块数。索引里唯一的正文在全文表 `index_fts` 的 `body` 列。

## 二、反链

`wem-knowledge/src/index/store.rs` 的 `IndexStore::refs_to` 回答「谁引用了某个目标」。给它目标 ID 和种类，它交回 `Backlink` 的列表，每条是 `from_block` 和 `doc_id`，按写入的先后排。它走 `(target_id, kind)` 那个索引。用例在 `store.rs` 的 `rows_come_back_as_they_were_written` 里。

到这里是索引库能做的。把结果交到调用方手里的接口还没有做，`documents.*` 和 `blocks.*` 两组方法里没有查反链的方法。查出来的结果只有块 ID 和文档 ID，引用处的文字、所在文档的标题和位置都没有。目标已经不在了的检查还没有做。链接的文字写在 Markdown 里，按目标现在的标题现算显示文字也还没有做。

## 三、搜索

接口是 `blocks.search`。参数是 `query`，可省的 `doc_id` 和 `limit`。返回 `{ "hits": [...] }`，每条命中是 `wem-protocol/src/knowledge/wire.rs` 的 `SearchHit`：`block_id`、`doc_id`、`body`。`doc_id` 给了就只搜那一篇。`limit` 不给是 50 条，`store.rs` 的 `search` 再把它夹到 1 到 200 之间，超过 200 的按 200 算。`query` 去掉首尾空白后是空的，直接回空列表，不查库。

`wem-daemon/src/ws/knowledge_rpc.rs` 的用例 `search_returns_hits_with_their_text` 里，两篇文档，只有「甲」里有一段「工具系统的笔记」。搜索的参数是：

```json
{"query":"工具"}
```

返回：

```json
{"hits":[{"doc_id":"…","block_id":"p1","body":"工具系统的笔记"}]}
```

把 `doc_id` 指向「乙」，返回的 `hits` 是空数组。

实现在 `search` 这一条 SQL 里，两条路合起来走：

```sql
SELECT block_id, doc_id, body FROM index_fts WHERE index_fts MATCH ?1
    AND (?2 IS NULL OR doc_id = ?2)
UNION
SELECT block_id, doc_id, body FROM index_fts WHERE instr(body, ?3) > 0
    AND (?2 IS NULL OR doc_id = ?2)
ORDER BY doc_id, block_id
LIMIT ?4
```

`?1` 是整段输入加引号再加 `*`，当成一个带前缀的短语查。输入里的引号按全文索引的写法加倍，不会被当成查询语法。`?3` 是原样的输入，`instr` 在正文里找子串。`UNION` 把两条路都命中的块合成一条。

西文走第一条路。全文表是 SQLite FTS5 的虚拟表，分词器是 unicode61。它按空格和标点切词，不分大小写，所以搜 `Design` 能命中 `design`，也能命中以它开头的词。汉字走第二条路。unicode61 不切开连续的汉字，一串汉字是一个词，第一条路只在整串正好以输入开头时才命中，其余靠子串匹配。`store.rs` 的用例里正文是「工具系统的 design 笔记 1」，搜「工具」「Design」「笔记」「design 笔记」都命中它。

只有文本块在全文表里，代码块和公式块搜不到。结果按 `doc_id`、`block_id` 排，不按相关程度。命中带 `body`，因为索引里存着块的整段正文，调用方拿它就能把命中那一行画出来，不用再打开包。

索引在每次存盘时按篇重建。别的工具直接改文件时，重扫之后搜索才看得到。

## 四、还没有做的

- 反链的接口。索引库有 `refs_to`，没有方法把它的结果交出去。
- 失效引用的检查。目标文档或块已经不在了，现在没有地方把它标出来。
- 显示文字按目标现算。链接显示的是 Markdown 里写的那几个字。
- 中文分词。现在靠子串匹配兜底，没有按词命中，也没有相关程度排序，结果按文档和块的 ID 排。
- 命中片段和高亮。命中带回的是整段正文。
- 按块类型或文件夹过滤。现在只能限定一篇文档。
- 按属性找块。`index_blocks` 记了 `props`，没有查询方法。
- 提及。提到但没连线的块，没有做。

回到开头。哪些笔记提到《存储篇》，答案在 `index_refs` 里，`refs_to` 按目标查就有，送到界面的接口还没有做。一个词出现在哪几段，`blocks.search` 现在就能答，西文按词命中，汉字靠子串匹配兜底。