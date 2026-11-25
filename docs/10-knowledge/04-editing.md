# 改文档

你在编辑器里打开《块树重构》，把段落「旧的存储装不下嵌套的结构。」拖进提示块，又在另一段的中间按回车拆出一段，然后在另一个窗口里打开同一篇笔记。拖动和回车各动了磁盘上的什么，中途出错时文件变成什么样，另一个窗口靠什么知道要重新拉一次？

## 一、唯一的写入口

一篇文档在磁盘上是一个包。空间是装着包的文件夹，索引是从包算出来的查询结构，可以随时重建。改一篇文档只有一条路，收在 `wem-knowledge/src/space.rs` 的 `Space::edit` 里：打开包，在树上改，存盘，重建这一篇的索引。四步在同一个函数里按顺序做，因为拆到别处就保证不了一起成功。

1. 打开。按文档 ID 到索引里查到文件路径，读出包，解析成块树。
2. 改。调用方给的闭包在树上做块操作。操作不成立时树恢复原样，函数在这里返回错误，文件没有被碰过。
3. 存盘。`wem-knowledge/src/wemd/package.rs` 的 `Package::save` 先写同目录下的临时文件，写完再改名替换原文件。中途失败时原文件完好，临时文件删掉。
4. 重建索引。把包重新算成索引行，在索引库里按篇替换：先删这篇的旧行，再插新行，一个事务。

失败落在哪一步，磁盘上的结果就不一样。前两步失败，文件和索引都没动。存盘失败，文件还是旧的，索引也是旧的。存盘成功而索引没写进去，文件已经是新的，索引还是旧的，接口返回内部错误。这时文件监听会看到这次存盘，防抖之后重扫一遍，发现正文哈希和索引里记的不一样，就把这一篇重建。索引在这一步补齐。

新建、改标题、换文件夹、删除走的是同一条路的前后两段。`Space::create` 生成文档 ID，建一棵只有根的树。`Space::rename` 和 `Space::move_to` 先按版本号核对，标题或文件夹没变就把当前这一版交回去，变了才往下走。三者在 `Space::write` 里定文件名、存盘、重建索引。文件名按标题定，`wem-knowledge/src/naming.rs` 的 `file_name` 把不能当文件名的字符换成下划线，同一文件夹里重名时加序号。改名或换文件夹时，新文件写好、索引更新之后才删旧文件；旧文件删不掉不算失败，日志里记一条。`Space::delete` 先删文件，再删索引行。

## 二、位置与四个操作

位置由 `wem-protocol/src/knowledge/change.rs` 的 `Position` 表达，三个键都可省。`parent` 是要挂进去的父块，省略就是文档根。`after` 和 `before` 是同一层里的锚点，块排在锚点后面或前面。两个都给时 `after` 优先，都不给就排到最后。锚点必须是那个父块自己的孩子，不然操作失败，错误是 `AnchorNotHere`。

把新段落排在「为什么要换」之后，位置写成 `{"after":"20261123120001-a1b2c3d"}`。把一段提醒放进提示块、排在已有的那句提醒之后，位置写成 `{"parent":"20261123120003-7h8j9k0","after":"20261123120004-l1m2n3p"}`。ID 是示意的。

四个操作在 `wem-knowledge/src/ops.rs`，都在一篇文档的树上做，`blocks.move` 没有换文档的参数：

- `insert` 把一个块连着子树放到位置上。块的 ID 已经在这篇文档里有了就拒绝，错误是 `DuplicateId`。
- `update` 只改 `BlockChange` 里给了的地方：类型、正文、引用、属性。正文和引用有三种给法，不给是不动，给 `null` 是清掉，给字符串是设成它。属性分两组，`set_props` 同名覆盖，`remove_props` 删掉。子块不动，换类型时属性原样留着。
- `r#move` 把一个块连着子树挪到另一个位置。目标父块或锚点落在被挪的块自己或它的子树里就拒绝，错误是 `IntoItself`。先摘下来再算位置，原来排在它后面的锚点按摘掉之后的下标找。
- `delete` 删掉一个块，连着它的子树。

每个操作做完都过两道检查，在 `ops.rs` 的 `finish` 里。`wem-knowledge/src/wemd/body.rs` 的 `validate` 查结构：ID 唯一，ID 和类型名非空，根是 `doc`。`wem-knowledge/src/rules.rs` 的 `check` 查类型：列表只装列表项，叶子不装子块，列表、`blockquote`、分割线没有正文，只有引用块有 `ref`，受检查的属性形状对。任何一道不答应，树恢复成操作之前的样子，错误原样返回。所以一个操作要么整件事做成，要么什么都没发生，磁盘上不会有半个结果。

`ops.rs` 的测试里有几个被拒绝的例子：把段落放进列表，错误是 `ListHoldsItemsOnly`；把带着子块的列表改成段落，错误是 `LeafWithChildren`；给标题的 `level` 设 9，错误是 `BadProperty`。

## 三、版本号

打开文档和每次改动交回的 `DocumentSnapshot` 里有一个 `version`，它是这一版正文的哈希。`wem-knowledge/src/index/rows.rs` 的 `of` 把整篇正文写成规范形式，算 SHA-256，取前 128 位写成 32 个十六进制字符。规范形式从标题开始，所以改标题版本也变。

改动的请求都可以带 `version`，是调用方读到的哪一版。`Space::open_checked` 打开包之后算一遍哈希，和它比。对不上就拒绝，错误是 `SpaceError::Stale`，文件不动。带了版本号的改动只会落在调用方读过的那一版上。不带就是不检查，操作按锚点生效。

人的操作和 AI 的操作在这里分开。编辑器一直开着这篇文档，操作按块 ID 定位，块 ID 不变，别处改了什么不影响锚点，所以不带版本号。锚点所在的块被别人删了，操作失败，编辑器重新拉一次。AI 先读文档，过一段时间再写，中间文档可能变了，所以它的操作应该带上读到的版本号，旧了就被拒绝。给 AI 用的文档工具还没有做。

## 四、接口

两组方法在 `wem-daemon/src/ws/knowledge_rpc.rs` 的 `handle_document` 和 `handle_block` 里处理，方法名在 `wem-protocol/src/rpc.rs` 的 `methods`。

`blocks_are_inserted_by_position_and_the_new_tree_comes_back` 这个用例里，先建了一篇「笔记」，再往里插一段，参数是：

```json
{"doc_id":"…","block":{"id":"p1","type":"paragraph","content":"一"},"at":{}}
```

交回来的是 `DocumentSnapshot`，`wem-protocol/src/knowledge/wire.rs` 里定义成整棵树加版本号：

```json
{"document":{"id":"…","type":"doc","title":"笔记","props":{},"children":[
  {"id":"p1","type":"paragraph","content":"一","props":{},"children":[]}
]},"version":"…"}
```

两组方法的参数和返回：

| 方法 | 参数 | 返回 |
|---|---|---|
| `documents.list` | 无 | `{ "documents": [{ "doc_id", "title", "folder" }] }`，按路径排 |
| `documents.get` | `doc_id` | `DocumentSnapshot` |
| `documents.create` | `title`，`folder` 可省 | `DocumentSnapshot` |
| `documents.rename` | `doc_id`，`title`，`version` 可省 | `DocumentSnapshot` |
| `documents.move` | `doc_id`，`folder`，`version` 可省 | `DocumentSnapshot` |
| `documents.delete` | `doc_id`，`version` 可省 | `{ "ok": true }` |
| `blocks.insert` | `doc_id`，`block`，`at` 可省，`version` 可省 | `DocumentSnapshot` |
| `blocks.update` | `doc_id`，`block_id`，`change`，`version` 可省 | `DocumentSnapshot` |
| `blocks.move` | `doc_id`，`block_id`，`to`，`version` 可省 | `DocumentSnapshot` |
| `blocks.delete` | `doc_id`，`block_id`，`version` 可省 | `DocumentSnapshot` |

每个改动都把新的整棵树交回来，调用方不用自己算改动落在了哪里。`block` 是一个完整的块，ID 由调用方给，服务端只查它非空、这篇里没有重复。`at` 省略就是文档根的末尾，`to` 必须给。`documents.list` 里的每一项是 `wire.rs` 的 `DocumentSummary`，`folder` 是路径去掉文件名那一段，在根上的是空串。

错误在 `wem-daemon/src/error.rs` 里翻译一次，错误码在 `wem-protocol/src/jsonrpc.rs`：

| 情况 | 错误码 | 消息 |
|---|---|---|
| 文档不在空间里 | `NOT_FOUND`，-32001 | 未找到: 文档 ID |
| 版本旧了 | `VERSION_CONFLICT`，-32002 | 文档 ID 在你读过之后被别人改过了，重读之后再改 |
| 块、父块或锚点找不到，操作不合规则，文件夹不合法，参数解不开 | `INVALID_PARAMS`，-32602 | 操作自己的那句话，比如「定位用的块 … 不是文档根下面的孩子」 |
| 读不了文件夹，包打不开，索引库出错 | `INTERNAL_ERROR`，-32603 | 原因 |
| 方法名没有 | `METHOD_NOT_FOUND`，-32601 | 未知 method |

找不到文档是 -32001。找不到块是 -32602，它算参数给错了。客户端凭 -32002 决定重读，不是当成失败放弃。

## 五、通知

每次改动处理完，`knowledge_rpc.rs` 调 `Knowledge::announce` 发一条事件。新建、改标题、换文件夹、改内容都是 `Changed`，删除是 `Deleted`。`wem-daemon/src/ws/broadcaster.rs` 把事件转成通知发给所有连接：`document.changed` 和 `document.deleted`，参数只有 `doc_id`。发起改动的那条连接也收得到。

通知不带操作。`wem-protocol/src/rpc.rs` 的 `notifications::DOCUMENT_CHANGED` 的注释里写了理由：带操作就要在协议里再定义一套能序列化的操作，每个界面还要写一遍怎么应用它，两边迟早会不一致。树不大，收到通知的界面重新拉这一篇。

自己保存引起的文件变化不会再从监听那里产生一条通知。监听看到文件变了，防抖之后重扫，但存盘那一步已经把索引更新了，扫描发现时间、大小和正文哈希都和索引里一致，什么也不发。

外部改动靠监听。`wem-daemon/src/knowledge.rs` 的 `watch` 递归监听空间文件夹，任何一个文件事件都送进通道。异步任务收到第一条事件后不立刻扫，等 `DEBOUNCE` 这 300 毫秒内没有新事件才调 `rescan`。编辑器存一次盘会连着触发好几个事件，等它们停下来再扫。重扫之后，新建或重建索引的文档发 `Changed`，消失的发 `Deleted`，同一篇出现在两个文件里的只记日志。

## 六、一把锁

`Knowledge` 把 `Space` 放在一把锁后面：`space: Mutex<Space>`。`with_space` 拿到锁再跑调用方的闭包。打开、改动、重扫都从这里走，所以它们排成队列，先来先服务。这把锁是阻塞的 `std::sync::Mutex`，documents 和 blocks 两组处理是同步的，锁不会跨 `await` 持有。锁被毒住时接着用：别的线程拿着它的时候 panic 了，但 `Space` 没有会被改坏的内部状态，每个方法都是读文件、写文件、动索引。

只读索引的事不占这把锁。`documents.list` 和 `blocks.search` 只碰索引，走 `Knowledge::index`，不用等正在改文档的那一个。它们仍然要等索引库自己的锁，那是数据库连接上的排队，和会话的表共用。

## 七、编辑器的一次按键

网页编辑器把按键拼成这些调用，代码在 `wem-web/src/renderer/src/components/editor/core/Commands.ts`。在段落中间回车是 `executeSplit`：先 `updateBlockContent` 把当前块截成前半段，再 `createBlock` 把后半段作为新块插在它后面。列表项末尾回车，新块也是列表项。空列表项上回车是 `deleteBlock`，然后整篇重拉。段首退格是 `executeMerge`：`updateBlockContent` 把本块正文接在前一块后面，再 `deleteBlock`。Tab 是 `executeIndentListItem`，前一项下面没有子列表就先 `createBlock` 一个，再 `moveBlock` 进去。Shift+Tab 是 `executeOutdentListItem`，`moveBlock` 到父级列表项之后。

每次调用在服务端是一个操作、一次存盘。接口里没有一个请求装几个操作的方法，所以一次回车在磁盘上是两次保存，第二次失败时第一次已经落下。编辑器的处理是失败后整篇重拉。它的接口层 `wem-web/src/renderer/src/api/knowledge.ts` 还是按旧接口写的，方法名和参数形状都对不上，现在连不上新后端。

回到开头。拖动是一次 `blocks.move`，回车是一次 `blocks.update` 加一次 `blocks.insert`，每次调用各自走一遍打开、改树、存盘、重建索引，失败时文件不变。另一个窗口靠 `document.changed` 知道这篇变了，重新拉一次就是最新的树。