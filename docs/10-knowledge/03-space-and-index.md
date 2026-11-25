# 空间与索引

你在空间里建了几个文件夹，把笔记一篇篇放进去。后来你用文件管理器改了一个文件名，把一篇从资料挪到归档，又删掉了一篇。再打开 Wem，列表要对得上，搜索要能搜到新的正文。文件夹里的变化，怎么变成索引里的变化？

## 一、空间是什么

空间是一个装着文档包的文件夹，和它的索引。文档包一篇一个文件，里面是正文和资源。文件夹是事实，索引是从包里算出来的。删掉索引库，重新扫一遍空间，行能重新算出来，和原来一致。

空间是文档唯一的写入口。改一篇文档只有一条路：打开包、在树上改、存盘、重建这一篇的索引。这几步收在 `wem-knowledge/src/space.rs` 的 `Space::edit` 里，拆到别处就不能保证这几步一起成功。调用方可以带上读到的版本号，文档此后被别人改过，这次修改就拒绝。

空间默认放在数据目录的 `notes` 下。`wem-daemon/src/init.rs` 的 `open_knowledge` 用数据库所在的目录拼出 `notes`，目录不在就建。

空间根下有三个目录不扫：`assets`、`widgets`、`plugins`，定义在 `wem-knowledge/src/space.rs` 的 `RESERVED`。它们各有自己的管理方式。只在空间根上不扫，更深的同名目录是用户自己的文件夹，照常扫。文件名和目录名以点开头的也不扫。

## 二、文件名和文件夹

文件名用标题。`wem-knowledge/src/naming.rs` 的 `file_stem` 把标题里不能当文件名用的字符换成下划线：`< > : " / \ | ? *` 和控制字符。首尾的点和空格去掉。标题是空的，或者替换完只剩一串下划线，叫「未命名」。`wem-knowledge/src/naming.rs` 的测试 `file_names_come_from_titles` 给了几个例子：`a/b:c` 变成 `a_b_c`，`  名字.  ` 变成 `名字`，空标题变成 `未命名`。

重名时加序号。`file_name` 从 `标题.wemd` 试起，被占了就试 `标题 (2).wemd`、`标题 (3).wemd`。同名的文件如果是同一篇文档，ID 相同，就沿用这个名字，存盘时覆盖它，所以重复导入不会多出副本。同名的是别的文档，或者根本不是文档包，就不碰它，往后排。`wem-knowledge/src/space_tests.rs` 的测试 `a_new_document_with_a_taken_title_gets_a_number` 建了两篇都叫「甲」的文档，文件是 `甲.wemd` 和 `甲 (2).wemd`；`a_file_name_never_overwrites_someone_elses_file` 核对了同一篇沿用、别的文档往后排、不是文档包也往后排。

文件夹只接受空间里面的相对路径。`wem-knowledge/src/naming.rs` 的 `folder_path` 逐段检查：不能往上走，不能是绝对路径，不能落在三个保留目录里，也不能以点开头。`wem-knowledge/src/space_tests.rs` 的测试 `folders_are_checked_before_anything_is_written` 列了 `..`、`../外面`、`/根下`、`assets`、`widgets/plugins`、`.隐藏`、`./.git/x` 这些被拒的路径，Windows 上还拒 `C:\外面`。检查发生在写任何东西之前，连文件夹都不会建。

## 三、扫描

`wem-knowledge/src/space.rs` 的 `Space::scan` 扫描整个空间，让索引和磁盘对齐。每次都过一遍文件名、时间和大小。没变的文件不会被打开，所以代价和文件数成正比，和内容的大小无关。

规则逐条写：

- 时间和大小都没变的文件不打开，直接跳过。`Scan` 的 `unchanged` 记数。
- 索引里没有的文件：打开、算行、写进索引。`indexed` 记文档 ID。
- 换了路径、正文没变的文档：只改路径、时间和大小，不重建这一篇的索引。`relocated` 记文档 ID。
- 时间和大小变了的文件：打开，算出正文哈希。哈希和索引里一样，只更新路径、时间和大小；不一样，重建这一篇。
- 索引里有、磁盘上没有的文档：删掉它的行。`removed` 记文档 ID。
- 同一篇文档出现在两个文件里：采用登记在案的那个还在的，另一个当副本，不进索引。`duplicates` 记副本的路径。两边都认的话，每扫一遍，索引都会在两个路径之间来回改。

路径按空间根的相对路径记，统一用斜杠写。整个空间搬走也不会断。

## 四、索引

索引库是 SQLite 里的五张表，定义在 `wem-knowledge/src/index/schema.rs`。表名都带 `index_` 前缀，和会话的表、旧的知识库表共用一个数据库文件，各建各的，互相不知道对方。

- `index_docs`：空间里的每一篇文档一行。它在哪个文件里，标题是什么，正文哈希是多少，文件的时间和大小，块数。回答「哪篇文档在哪个文件里」。
- `index_blocks`：每个块一行。它在哪篇、父是谁、排在第几、有多深、是什么类型、属性是什么。正文不在这里，取内容回包里。回答「一个块属于哪篇」。
- `index_refs`：谁引用了谁。目标、种类、发起引用的块、所在的文档。回答「谁引用了某个目标」。
- `index_fts`：全文检索。`block_id`、`doc_id`、`body`。只有文本块进来，一个文本块一条。回答「哪些块的正文里出现过某个词」。
- `index_meta`：版本号。`schema_version` 这个键存着表结构的版本，现在是 1。

哪张表存正文？`index_fts` 的 `body` 存文本块的正文。`wem-protocol/src/knowledge/block.rs` 的 `BlockType::is_text` 认标题、表格、段落、列表项、提示块五种，代码块和公式块的正文是源码，不进。块的结构和定位在 `index_blocks`，块的内容本体在包里。

版本号是什么？`wem-knowledge/src/index/schema.rs` 的 `VERSION` 是索引表结构的版本，改了建表语句就加一。打开索引库时，`ensure` 读 `index_meta` 里的 `schema_version`，和 `VERSION` 对不上就清空全部索引行，再写回新的版本号。清空的是行，表留着。

## 五、怎么维护

改一篇文档的索引走按篇替换。`wem-knowledge/src/index/store.rs` 的 `IndexStore::replace` 先删这篇的旧行，再插新行，一个事务。中途失败时旧行保留。同一个路径只能对应一篇文档：文件被另一篇顶替后，原来那一篇的行要让位。`wem-knowledge/src/index/store.rs` 的测试 `one_path_holds_one_doc` 测了这件事。文件改名或移动时走 `relocate`，只改路径、时间和大小，不重建这一篇。

表结构版本对不上就清空重建。`schema::ensure` 在打开索引库时比对版本号，对不上就 `clear`，再写回新的版本。`wem-knowledge/src/index/store.rs` 的测试 `an_older_schema_is_emptied_on_open` 测了这件事。重建的代价是重新扫一遍空间，换来的是永远不用写迁移代码。

打开时扫一遍，之后靠文件夹监听。`wem-daemon/src/knowledge.rs` 的 `Knowledge::open` 先 `Space::scan`，再 `watch`。监听器递归监听空间根，文件一变，防抖 300 毫秒后重新扫一遍。内容或路径变了的文档各发一条 `Changed`，消失的文档发一条 `Deleted`，事件通道再转给全部连接。自己保存引起的文件变化不会发事件：存盘的时候索引已经跟着更新，扫描发现没有东西变了。

## 六、只读不占锁

列文档和搜正文直接查索引，不进空间的锁。`wem-daemon/src/knowledge.rs` 的 `Knowledge` 结构里，`space` 放在 `Mutex` 里，`index` 是另一个字段。`with_space` 拿锁用空间，`index` 直接返回 `&IndexStore`。列文档走 `docs`，搜正文走 `search`，两者都只碰索引库。

空间自己不管并发：同一个空间同一时间只能有一个调用方在改，由持有它的人保证，daemon 用一把锁。只读的事走索引，不用等这把锁。

## 七、旧库怎么迁过来

`wem-knowledge/src/migrate.rs` 的 `import_legacy` 把旧库里的文档导出成文档包，放进空间的文件夹。

旧模型里块是平铺的，父子关系在派生索引 `block_tree_index` 里。新模型里标题是叶子，不装子块，所以挂在标题下面的块导入之后提升一层，变成标题的兄弟。顺序照旧的排序键。文件夹照文档树来：子文档放在以父文档命名的文件夹里。

只在升级的时候跑，可以重复跑：同一篇文档每次都写进同一个文件。有一篇不合规不影响其它的，它被跳过并报出来，旧库原样留着。全部导出成功之后，调用方用 `drop_legacy_tables` 把旧表删掉。有一篇没导出去，旧表就得留着。

`wem-daemon/src/init.rs` 的 `open_knowledge` 在打开知识库之前先看 `has_legacy`。旧表还在就导出；`import.skipped` 是空的，才删旧表；不是空的，每一篇都记一条警告，旧表原样留着。旧表是那篇文档唯一的一份。

## 八、怎么检验它是对的

删掉索引库重扫，文档行和搜索结果一致。`wem-knowledge/src/space_tests.rs` 的测试 `dropping_the_index_and_rescanning_gives_the_same_rows` 先扫一遍记下 `docs` 和搜索结果，`clear` 清空，再扫一遍，断言这两样都和重建前一致。

索引器的行可以单独测。`wem-knowledge/src/index/rows.rs` 的测试不碰数据库，给一个包，核对算出来的行：`blocks_are_numbered_in_reading_order_with_their_place_in_the_tree` 核对块的阅读顺序、父块和深度；`references_come_from_the_ref_field_and_from_inline_links` 核对引用从 `ref` 字段和行内链接来，外链和代码块里的链接不进索引；`full_text_entries_hold_text_blocks_only` 核对只有文本块进全文条目；`the_hash_follows_the_canonical_text` 核对正文哈希跟着规范形式走；`a_broken_tree_is_not_indexed` 核对坏树算不出行。

回到开头。你改的文件名、挪的文件夹、删掉的那篇，下一次扫描会逐条对齐；列表和搜索查的是索引，索引算错了就清掉重扫。