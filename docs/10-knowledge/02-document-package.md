# 文档包

你写完一篇带截图的笔记，发给同事。同事不装 Wem，右键解压，看到正文和图片，都能打开。你自己回头改这篇笔记，改了什么要能看出来。发给别人的要能打开，自己改的要能对上，改动要能一行一行看清楚。这三件事怎么由同一个文件满足？

## 一、一个包里有什么

一篇文档是一个文件，扩展名 `.wemd`，内容是标准的 zip。解开是三样东西：`manifest.json`、`doc.json`，有资源时还有 `assets/`。

```
笔记.wemd
├── manifest.json     清单
├── doc.json          正文
└── assets/
    └── 9f2c7b04….png
```

上面的结构是示意的，哈希不是实测值。

清单记着包格式的版本和正文条目的名字。正文是一个 JSON 对象，整篇文档是一棵块树。资源一个文件一份。

条目的位置是固定的。清单必须在，名字必须是 `manifest.json`。正文条目的名字由清单指定，新包里是 `doc.json`。资源都在 `assets/` 下。

## 二、清单

清单只有两个键，写出来永远是一行，`format` 在 `text` 前面：

```json
{"format":1,"text":"doc.json"}
```

`format` 是包格式的版本号，现在恒为 1，定义在 `wem-knowledge/src/wemd/manifest.rs` 的 `FORMAT`。格式变了就写一次性的迁移命令，把所有包升上去，不留新旧两种读法。现在只有版本 1，迁移命令还没有做。读到版本不是 1 的包，打开直接报错。

`text` 是正文条目的名字。新包里是 `doc.json`。老包的清单里写的是哪个条目，就读哪个。文档的 ID 和标题只写在正文里，清单不再写一遍。

读包时先取清单。`wem-knowledge/src/wemd/package.rs` 的 `Package::read` 先找 `manifest.json`，再按 `text` 取正文。

## 三、规范形式

规范形式保证三件事：解析再保存，文件逐字节不变；diff 只显示真的改动；损坏能被发现。

正文的规范形式由 `wem-knowledge/src/wemd/body.rs` 的 `canonical` 打印：一个块占一行，键先写 `id` 和 `type`，其余按键名排序，`children` 永远最后；字符串只转义 JSON 必须转义的字符，中文原样输出；缩进固定两个空格；末尾有换行。`parse` 读进来是宽容的，多余的空白、另一种键序、认不出的键都能读；`canonical` 写出去是严格的，同一棵树永远写出同一串字节。`wem-knowledge/src/wemd/body.rs` 的测试 `canonical_text_round_trips_byte_for_byte` 把规范形式读进来再打印，逐字节相等；`uneven_input_is_printed_in_canonical_form` 把不规范的输入打印成规范形式。

包的规范形式由 `wem-knowledge/src/wemd/archive.rs` 的 `write` 定：条目顺序固定，先是清单，再是正文，资源按 ID 排序；时间戳固定为 1980 年 1 月 1 日；清单和正文压缩，资源不压缩；不写附加字段，文件名用 UTF-8。`wem-knowledge/src/wemd/package.rs` 的测试 `a_package_round_trips_byte_for_byte` 用同一个包读出来再写回去，字节不变。

压缩后的字节可能随压缩库的版本变化。所以逐字节一致这条保证的范围是同一个版本的工具。解包之后，条目的内容在任何版本下都一致。

改一个块只动它那一行。`wem-knowledge/src/wemd/body.rs` 的测试 `editing_one_block_changes_only_its_line` 改一段话，正文里只有它那一行变了，行数不变。

## 四、资源

资源的条目名是内容哈希加扩展名，形如 `assets/<32 位哈希>.png`。

哈希是内容 SHA-256 的前 128 位，写成 32 个小写十六进制字符。`wem-knowledge/src/wemd/assets.rs` 的 `AssetId::of` 算出它，`AssetId::entry_name` 拼出条目名。块用 `ref` 写这个哈希，不写路径。

扩展名从 MIME 类型来。`wem-knowledge/src/wemd/assets.rs` 的 `Asset::new` 先按 `extension_for_mime` 查常见的 MIME 类型，参数和大小写不影响判断；取不到就按内容的前几个字节认，`sniff_extension` 认得 PNG、JPEG、GIF、BMP、PDF、Ogg、WAV、WebP、MP4、MP3、SVG；再取不到用 `bin`。

同一个哈希只有一个条目。同一张图贴两次，两个块引用同一个 ID，包里只有一份。读的时候重算哈希，对不上就知道内容坏了。

## 五、读与写

打开一个包分四步，都在 `wem-knowledge/src/wemd/package.rs` 的 `Package::read` 里：读清单，按条目名取正文，把正文解析成块树，资源逐个核对内容哈希。

校验有三样。清单的 `format` 必须等于 1，否则报 `UnsupportedFormat`。正文必须能解析并通过 `validate`：根的类型是 `doc`，`id` 和 `type` 不为空，`id` 在一篇里唯一，属性里没有正文字段的名字。资源的内容算出来的哈希必须和条目名里的 ID 相等，否则报 `CorruptAsset`。

认不出的条目跳过，不报错。`wem-knowledge/src/wemd/package.rs` 的测试 `unknown_entries_are_skipped` 在包里塞一个 `notes/readme.txt`，读出来的包和原来一样。但 `assets/` 下的条目必须符合资源条目名的形状，`assets/readme.txt` 这种会报 `BadAssetEntry`。

认不出的键进属性，内容不丢。`wem-knowledge/src/wemd/body.rs` 的测试 `unknown_keys_are_kept_as_properties` 在块上写一个 `whatever`，读出来在 `props` 里，写回去还在。同一个对象里写了两个相同的键，按 JSON 的惯例后一个生效，格式库不拦。

存盘在 `wem-knowledge/src/wemd/package.rs` 的 `Package::save`：先写同目录下的临时文件，名字是 `.` 加原文件名加 `.tmp`，写完再改名替换原文件。中途失败时原文件完好，临时文件删掉。写之前先校验块树，不合法的树不写。

## 六、坏了怎么认

包被截断，整包报错。zip 的目录在文件末尾，截断后目录就没了。`wem-knowledge/src/wemd/archive.rs` 的测试 `a_truncated_package_is_reported_not_misread` 把包截掉一半，`archive::read` 报 `ArchiveError::Zip`，不会读出半个条目当成完整的。

资源对不上，报 `CorruptAsset`，错误里带着条目名。`wem-knowledge/src/wemd/package.rs` 的测试 `asset_content_is_checked_against_its_name` 把一张图的内容换成一句话，打开就报这一条。

结构错误各报各的。清单缺失报 `MissingManifest`；清单指的正文不在报 `MissingText`；清单不是合法 JSON 报 `BadManifest`；清单或正文不是 UTF-8 报 `ManifestNotUtf8` 或 `TextNotUtf8`；根不是 `doc`、`id` 为空、类型为空、`id` 重复，分别报 `BodyError` 的 `RootType`、`EmptyId`、`EmptyType`、`DuplicateId`。`wem-knowledge/src/wemd/package.rs` 的测试 `broken_packages_name_what_is_wrong` 覆盖了版本不认、清单缺失、正文缺失、资源目录下名字不对这四种。属性里藏了正文字段的名字，写的时候报 `ReservedKey`；读文件时正文字段不会进属性，所以这一条只在程序自己拼树时出现。

只读取完整正文条目的抢救读取还没有做。包损坏后无法打开。

把资源在文档包和空间之间转移还没有做。现在资源只有内嵌这一种，空间根下的 `assets/` 目录只是留着不扫，没有代码把资源放进去或取出来。

回到开头。同事拿到的是标准 zip，解开就能看；你自己改的是同一份包，每次保存都重写整个文件，规范形式保证 diff 只显示真的改动。