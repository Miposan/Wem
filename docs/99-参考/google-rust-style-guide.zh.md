# Google Rust 风格指南

这是 Google 的风格指南，管的是 Google 内部使用 Rust 时的写法：排版、API 设计、实现取舍都算「风格」。它要求先遵循 rust-lang 官方的 [Rust Style Guide](https://doc.rust-lang.org/nightly/style-guide/) 和 [Rust API Guidelines](https://rust-lang.github.io/api-guidelines/)，两者与本指南冲突时以本指南为准。除了一致性和可读性，本指南还多服务一个目标：让大规模重构（Large-Scale Change，下称 LSC）更容易做。

原文：<https://google.github.io/styleguide/rustguide.html>。抓取时的原始 HTML 存档在同目录的 `google-rust-style-guide.html`。

**关于译文**

- Rust 概念保留英文原词：crate、module、trait、impl、newtype、prelude、extension trait、getter/setter、LSC 等；类型和函数的写法（`Option`、`Result`、`Vec<T>`）一律不译。表意词译成中文，例如 readability 译作可读性。
- `[chrome]`、`[Fuchsia]` 这类标注指向 Google 内部代码库，原样保留。标了 `[chrome]` 的规则只在 Chrome / Chromium 代码库适用，标了 `[Fuchsia]` 的只在 Fuchsia 适用，正文里 `[Chrome]`、`[Fuchsia]` 开头的小条目是同样的意思。
- 代码块按原文保留，块内的英文注释不译，标识符不译。原文用 `~Ext` 这个记法表示「以后缀 Ext 结尾」（例如 `ForeignTypeExt`），译文照抄。
- 原文的 Rationale 译作「依据」，Exception / Exceptions 译作「例外」，Note 译作「注意」，未作增删。

## 目录

- 背景
  - 适用范围
  - 风格指南的目标
- 遵循 Rust 公开风格规则
- 在语境中应用 API 设计规则
- 代码组织
  - 优先拆小 crate [chrome]
  - `rust_library` 源文件用平铺目录布局 [chrome]
  - 源文件和 leaf module 按主要的自定义项命名
  - 不要在非 leaf module 里实现 API
  - 不要用 glob import
  - 一条 `use` 只从一个 module 导入
  - 优先在局部作用域导入 trait
  - 调用顶层函数时带 module 名
  - 类型名导入后不加限定使用
  - 用合适的 import 机制 [chrome]
- 代码排版与观感
  - 用合适的格式化工具
  - 放弃自动格式化
- 所有权与借用
  - 避免 `Rc` 和 `Arc`
  - 优先借用，避免深拷贝
- 函数输入与输出
  - 不可变数据用最灵活的引用类型
  - 返回类型：迭代器还是自有集合
  - 函数参数：迭代器还是 slice
  - 接受 `Into`
  - 在 API 里优先用 `enum` 而不是 `bool`
  - 报告错误
- 类型
  - newtype 与类型别名
  - 优先用带名字段，而不是元组或非 newtype 的元组 struct
- trait
  - 需要时再加 trait 实现
  - 实现标准库已有的 trait，而不是自定义方法
  - 能用 `#[derive()]` 就用
  - 泛型还是 `dyn Trait`
  - 何时定义 trait，何时写固有实现
  - extension trait
  - 重要 trait 的具体指引
  - 重要的 `From` 实现要配套显式构造函数
  - 选项 struct 应实现 `Default`
- 并发
  - 处理 poison
  - 不要用 `async` / `.await` [chrome]
  - 不要通过 Rust 标准库起新线程 [chrome]
  - 用 `fuchsia_sync::Mutex` [Fuchsia]
- 宏
- 命名
  - 方法的命名
  - 生命周期的命名
  - 泛型参数的命名
  - extension trait 的命名
  - 初始化函数的命名
  - 避免缩写
- 何时写文档、怎么写
- Rust 的其他特性
  - unsafe 代码
  - 不用不稳定特性
  - getter 与 setter
    - 关于接受闭包的 accessor
  - 配套的 API 一起实现
  - 不要访问不属于自己的 `#[doc(hidden)]` 项
  - 谨慎使用 `const` 函数
  - 不要为非数学目的重载运算符
  - 公开暴露的 enum 加 `#[non_exhaustive]`
  - 带公开字段的公开 struct 加 `#[non_exhaustive]`
  - 函数上的 `#[must_use]`
  - 类型上的 `#[must_use]`
  - 不要在 `main()` 之前运行代码
- 实现层面的注意事项
  - 不要过度依赖类型推断
  - 优先用模式匹配，而不是先检查再 unwrap
  - 优先用 `expect` 而不是 `unwrap`
  - `match` `non_exhaustive` enum 时不要省掉分支
  - 断言要带上上下文
  - 直接循环更清楚时，不要用迭代器组合子链
  - 不要调用 `panic::catch_unwind`
  - 字符串拼接与替换优先用 `format!` / `write!`
- 按代码库选用测试框架
- 与本仓库的关系

## 背景

### 适用范围

本指南中规则的效力覆盖以下范围：

- **Android、Chromium 及其他代码库**：本指南制定时征求过这些代码库的意见，它们打算开始套用本指南。它们可能另有规定，说明套用的严格程度。等这些代码库正式采用本指南后，本节会补充说明。

### 风格指南的目标

总体而言，我们写这份文档的理由，与写 C++ 风格指南的理由相同。

多数风格规则源于下面列出的一个或几个目标。

- **规则应优先照顾可读性和可维护性，而不是写起来是否省事**。我们预期代码会在仓库里存在很久。只要一条规则能提升可读性，写代码时为此多花的力气，长期看就值得。
- **规则应更利于自动化**。Google 内部大规模重构（LSC）很常见，代码一致能让 LSC 更容易执行。
- **规则应尽可能与更大的 Rust 生态保持一致**。Rust 生态在风格上已经相当统一。能沿用就沿用，这样可以减少意外，也让学 Google 的 Rust 风格更省力。
- **规则要值得**。Google 的每一位 Rust 开发者和审查者都得把这些规则记在心上，所以要谨慎，只收录确有实效的条目。
- **规则可以帮助避免琐碎的风格分歧**。很多风格问题，讲道理的人之间本来就会各执一词，这类分歧在评审 CL（changelist，待评审的改动）时经常出现。有条文可依，就不必每次重新吵一遍。只为这一个目的、没有其他好处的规则要尽量少。

## 遵循 Rust 公开风格规则

遵循官方公开的 Rust 风格规则，直到它与本指南冲突为止。

- [Rust Style Guide](https://doc.rust-lang.org/nightly/style-guide/)
  - 多数代码排版约定由 rustfmt 自动执行。
- [Rust API Guidelines](https://rust-lang.github.io/api-guidelines/)

所谓「冲突」，指本指南推荐了官方 Rust Style Guide 明确不鼓励、或者与它主要提倡的做法相反的模式。

本指南为什么会偏离常规的 Rust 风格规则？

多数风格指南有三个目标：一致性、可读性、推动良好的 API 设计。具体选哪个做法并不重要，事先把选择定下来对所有人都有好处，可以少吵无谓的架。

本指南认同这三个目标，但还多一个不常见的目标：为大规模重构（LSC）铺路。Google 这类大型代码库偶尔要做跨越整个代码库的重构，这类重构靠工具辅助。要让工具干得顺，代码就得是工具容易处理的形状。一致性对此有帮助，刻意选择对重构友好的模式同样有帮助。

## 在语境中应用 API 设计规则

应用与 API 设计相关的规则时，先分清两类代码：

- 库代码（library code）
  - 供其他项目使用，可能是应用，也可能是别的库。
  - 解决相对通用的问题。
- 应用代码（application code）
  - 只在一个应用内使用。
  - 解决更具体的问题。

对库代码，与 API 设计相关的风格规则是硬要求。

对应用代码，API 设计规则是强烈建议。应用代码是为解决具体问题写的，套用这些规则时要记住：它一般应优先选择简单直接，而不是广泛的可复用性。避免过早泛化和抽象，聚焦满足眼前的需要。

## 代码组织

先统一两个术语。

- **crate** 是编译单位。一个 crate 总包含一个无名 Rust module，即「根 module」。
- Rust 的 **module** 是 crate 内的代码组织单位。Rust module 用来控制名字的可见性。module 可以嵌套，也可以用来把代码拆到多个文件和目录。

下面几节要说明的是：在 Chromium 里，这些「把 module 拆到多个文件」的可能做法，**最好不要**全用上。

### 优先拆小 crate [chrome]

Chromium 里优先用小的 crate，理想情况下一个 crate 就是一个文件，只专注一个抽象，但不强求。代码能拆成小 crate 就拆。

一个 crate 对应一条 `rust_static_library`（chrome）构建规则，其中可以包含一个或多个 `.rs` 文件。

补充考虑：

- 根 module 可以把 leaf submodule 的公开 API 重新导出（`re-export`），这样 submodule 就成了 crate 的实现细节，使用者不必知道它们存在。
- 小 crate 这条规则同样适用于有 submodule 和没有 submodule 的 crate。先判断这些 API 是否必须放在同一个 crate，再考虑用 submodule 来组织 API。
- 如果决定用 submodule，就按本指南的文件结构要求来。

当 [trait impl coherence rules](https://smallcultfollowing.com/babysteps/blog/2015/01/14/little-orphan-impls/) 迫使多个类型和 trait 必须装进同一个库，或者你在构建一个大型基础库时，允许使用更大的 crate。

依据：Chromium 推荐细粒度的库 target，原因有三：代码库规模极大；往构建图里加依赖会产生非局部影响；需要提升并行编译和构建缓存的性能。

### `rust_library` 源文件用平铺目录布局 [chrome]

在 Chromium 里，属于同一个 `rust_library`（即一个 Rust crate）的 `.rs` 源文件必须放在同一个目录下。

不要用子目录组织属于同一个 crate 的文件。如果觉得有必要把一个 crate 的文件分到子目录里，这是一个很明确的信号：这个 crate 已经太大，该拆了。

这种 crate 布局是刻意与开源仓库常用的 [Cargo](https://doc.rust-lang.org/cargo/) 目录结构不同的。

例外：`//third_party` 下同时用 Cargo 构建的 Rust 代码，仍按 Cargo 的常规目录结构。

依据：Chromium 的做法出于以下几点考虑。

- 基于优先拆小 crate 的偏好，多数 `rust_library` target 只会含一个源文件。
- 由上一条，若给每个 `rust_library` target 都建一个目录，多数目录里只放得下一个文件。
- 多文件的 `rust_library` target 也不该为 submodule 单独建目录；这样做法才一致。

### 源文件和 leaf module 按主要的自定义项命名

当一个 leaf module 有一个主要的自定义项（例如 `Foo`），这个 module 就按该项命名（例如 `mod foo` 和 `foo.rs`）。

不以某个特定抽象为主的 leaf module，可以随意命名。

依据：这样一眼就能看出一个源文件或 leaf module 装的是什么、为什么存在。

### 不要在非 leaf module 里实现 API

非 leaf module 里只应出现 module 声明（不是定义）和 `re-export`。

注意，按 leaf module 的定义，一个 module 里带下面这些 submodule 仍算 leaf module：`mod test`，以及 `#[cxx::bridge]` 这类跨语言绑定 module。

例外：

- 非 leaf module 里放少量把各部分「串起来」的核心实现代码，可以接受。目标是别让这些 module 里堆太多代码。

依据：这样更容易找到东西，也避免把结构和内容混在一起。

### 不要用 glob import

不要用 glob import，只有下面这几种情况可以自行决定是否使用。

- 内联 module 中的 `use super::*`
- `use enum::*`，写在 enum 的方法体内，以及主要处理该 enum 的函数内
- 非 leaf module 中的 `pub use submodule::*`
- C++ 互操作：同一个 C++ namespace 在不同 Rust crate 里可能对应不同 submodule，此时可以用 glob import 把这些 namespace 合并成一个私有副本。例如：

```rust
mod absl {
    pub use status::absl::*;
    pub use strings::absl::*;
}
```

在这个假设的例子里，Rust 侧就能像 C++ 一样写 `absl::Status` 和 `absl::StrCat`，而不必写成 `status::absl::Status` 和 `strings::absl::StrCat`。

这种用法只能用于合并 C++ namespace，合并出来的 module 不得是公开的。

如果用到的第三方 crate 提倡 prelude，是否允许由审查者自行决定。

这也意味着应当避免自己定义 prelude。

依据：glob import 会加重代码清理者执行 LSC 的负担；在没有 xrefs（交叉引用）的场合，也很难判断一个类型从哪来。

### 一条 `use` 只从一个 module 导入

这条规则对应 rustfmt 的 `imports_granularity = Module` 设置。

基本要求是：`use` 语句的 `{..}` 块里不应再出现 `::`。例如：

```rust
use foo::Foo;
use foo::bar::Bar;
use foo::bar::Baz;
```

```rust
use foo::Foo;
use foo::bar::{Bar, Baz};
```

```rust
use foo::{Foo, bar::Bar};
```

### 优先在局部作用域导入 trait

把 trait 写在函数体内导入，除非这个 trait 的方法在整个文件里被大量使用。

```rust
fn foo(s: &str) -> Result<u8, std::num::ParseIntError> {
    // Import the trait within a function, not at the module scope.
    use std::str::FromStr;

    u8::from_str(s)
}
```

### 调用顶层函数时带 module 名

要用其他 module 或 crate 定义的顶层函数时，导入它的 module，然后按 `modulename::functionname()` 调用。例如：

```rust
use std::mem;

let x = mem::transmute(y);
```

```rust
use std::mem::transmute;

let x = transmute(y);
```

例外：

- 导入的函数名本身足够有辨识度时，例如来自 C++ 的函数，C++ 里习惯直接调顶层自由函数。
- 在 Chromium 里，从小的、只做一件事的第一方 crate 导入函数时。
- module 名本身容易冲突时。例如 module 名是 C++ namespace 名，而多个 crate 定义了同名的 submodule。

依据：许多 Rust 代码库都保持这样一个习惯：不加限定的全小写名字视为本地名字，所以看到 `foo()` 就可以假定它来自本 module。这条规则主要是为了避免评审时争论，好处大体是一致性，以及对不看 xrefs 读代码的读者略有帮助。

### 类型名导入后不加限定使用

默认情况下，代码里引用类型和 trait 时不写 module 路径。例如写 `Regex`，不写 `regex::Regex`，在文件顶部或者相关函数内写 `use regex::Regex`。

例外：

- 有歧义时，可以直接引用带限定路径的常见名字，如 `io::Error`；也可以改名，例如 `use std::io::Error as IoError`。
- 有一大「组」类型时，例如 [rustc 的 `hir` module](https://doc.rust-lang.org/nightly/nightly-rustc/rustc_hir/hir/index.html)，其中包含大量 HIR 类型。
- 宏和生成代码里，那里强制写 `use` 适得其反。
- 依赖很多的代码里，如果全部导入会得到一个巨大而收益很小的 import 块。

依据：这条规则主要是为了避免评审时争论。

### 用合适的 import 机制 [chrome]

- [Chrome] 用 `chromium::import!()`。

## 代码排版与观感

### 用合适的格式化工具

用合适的格式化工具，例如 Chromium 里的 `git cl format`。

下面几项是写给风格指南作者的配置说明。如果某个代码库在意能在 stable 上构建，而某项 `rustfmt` 选项在它的 stable Rust 上还没有，可以选择不启用。

- 每行最多 100 列：[`max_width = 100`](https://rust-lang.github.io/rustfmt/?version=v1.6.0&search=#max_width)
- 十六进制字面量用小写字母，即 `0xab123cdef` 而不是 `0xAB123CDEF`：[`hex_literal_case = Lower`](https://rust-lang.github.io/rustfmt/?version=v1.6.0&search=#hex_literal_case)
- 宏匹配器格式化：[`format_macro_matchers = true`](https://rust-lang.github.io/rustfmt/?version=v1.6.0&search=#format_macro_matchers)
- 字面量里的不可见字符用转义表示。例如文本里要含零宽连接符，就写 `\u{200D}`。

### 放弃自动格式化

可以用 `#[rustfmt::skip]` 放弃自动格式化，但仅限以下情况。

- **手工对齐**：你有针对具体场景的理由，要让一段代码按某种方式对齐，例如若干相似的行要保持对齐才好读，或者一个构造矩阵的函数。
- **生成代码**：最好改用 genrule 生成。

重要：不要因为个人风格偏好就跳过格式化。

## 所有权与借用

### 避免 `Rc` 和 `Arc`

管理内存时优先用独占所有权和借用，而不是 `Rc` 和 `Arc`。

例外：

- 如果不用 `Rc` 和 `Arc`，所有权与借用结构就会复杂到不合理的程度，写不清、看不懂、维护不了，那就用。这属于判断题，在代码评审时讨论。

依据：一般来说，Rust 不用共享所有权的智能指针也能表示对象图。这类指针既带来运行时开销，也各自有独特的复杂度。从其他语言过来的工程师容易过早地用上 `Rc` 和 `Arc`。

### 优先借用，避免深拷贝

确实需要对象的深拷贝时才用 `.clone()`。

不要把 `.clone()` 当作借用的替代品。设计代码时就让它自然地顺着 Rust 的所有权和借用规则走。不过，如果借用关系复杂到失控，`.clone()` 是个务实的选择。

在克隆和借用之间做选择时，考虑代码的性能需求。

注意：这条建议不适用于克隆 `Rc` 或 `Arc` 指针。克隆引用计数指针不产生深拷贝，这正是它们的正常用法。

依据：深拷贝涉及内存分配和数据复制，代价可能很高。

## 函数输入与输出

### 不可变数据用最灵活的引用类型

函数接受借用的不可变数据时，用灵活度最高的引用类型。传指向数据本身的引用，不要传指向智能指针、容器或包装类型的引用。

| 用 | 不用 | 为什么 |
| --- | --- | --- |
| `&T` | `&Box<T>` | 借用 box 里的数据 |
| `&[T]` | `&Vec<T>` | 接受任意 slice，而不是特定容器 |
| `&str` | `&String` | 接受字符串 slice，而不是指向 owned String 的引用 |
| `Option<&T>` | `&Option<T>` | 借用 `Option` 里的数据 |

例外：

- 期望非线性字符数据时，例如 Rope / Cord。

背景可参考 Clippy 的两条 lint：[`borrowed_box`](https://rust-lang.github.io/rust-clippy/master/index.html#borrowed_box) 和 [ptr_arg](https://rust-lang.github.io/rust-clippy/master/index.html#ptr_arg)。

依据：接受不涉及具体智能指针、容器或包装类型的引用类型，函数会更通用、性能更好：调用方可以用各种方式持有数据，不必先复制一份。

### 返回类型：迭代器还是自有集合

能用迭代器返回时，优先不用 `Vec<T>`，迭代器可以是具体类型或 `impl Iterator`。

注意：在应用代码里，如果返回 `Vec<T>` 能让代码更简单，而迭代器在灵活性和性能上的好处又用不上，返回 `Vec<T>` 没问题。

例外：

- 多数调用方需要构造一个自有 vector。
- 函数实现本身天然就构造了一个 vector。
- 返回值多半要随机索引。
- 算法写成 `for` 循环更好，而强制分配的开销不大要紧。
- 函数的用途就是创建一个新的自有集合。
- 函数返回的是一个已经存在的 vector。

依据：高度可复用的库代码一般应力求提供更灵活、性能更好的 API。返回迭代器让调用方自行决定怎么消费数据：收集成 vector、在循环里处理，或者继续挂迭代器适配器。其中有些做法能让使用者避免不必要的分配。

在应用代码里，一个函数的使用方式往往更容易预测。如果明确知道性能不是问题，或者数据反正都要收集成 vector，那么返回 vector 会让 API 更简单。

### 函数参数：迭代器还是 slice

高度可复用的库代码如果只需要遍历输入，就应接受迭代器或 `impl IntoIterator`。

注意：在应用代码里，如果接受 slice `&[T]` 能让代码更简单，而迭代器在灵活性和性能上的好处又用不上，那就接受 slice。

依据：高度可复用的库代码一般应力求提供更灵活、性能更好的 API。接受迭代器的函数给调用方的是：

- 更灵活，数据可以来自任何集合。
- 更高效，数据不必先复制到一块连续内存。
- 更易组合，函数与迭代器链配合得更好。

在应用代码里，一个函数的使用方式往往更容易预测。如果明确知道性能不是问题，或者调用方反正手上都有个 vector，那么接受 slice 会让 API 更简单。

### 接受 `Into`

设计库 API 时，如果参数接收 `T`，而使用者手上的类型可能是好几种，那么在**调用点的顺手程度最重要**时，考虑接收 `impl Into<T>` 而不是 `T`。

提示：这要和代码体积膨胀的问题权衡，并不要求你在代码里大量使用 `Into<T>`。

注意：应用代码几乎永远不该用 `impl Into<T>` 参数。

依据：用 `impl Into<T>` 能让函数直接接受各种兼容类型的实参。例如接收 `impl Into<String>` 的函数，可以直接传 `String` 或 `&str` 字面量。

代价是要在「调用点省掉一次 `.into()`」和「泛型的成本」之间权衡，后者包括 API 签名更复杂、代码体积变大，有时还带来类型推断困难。

### 在 API 里优先用 `enum` 而不是 `bool`

参数的用途不明显时，用 `enum` 参数代替 `bool`。

如果确实要用 `bool`，考虑在实参位置加行内注释，说明这个 `bool` 是什么意思。

### 报告错误

按你的 API 契约选择错误报告机制：`Option`、`Result` 或 `panic!`。

**简单的失败用 `Option`**，前提是失败原因显而易见，调用方拿不到更多细节也没有损失。这适合标准且可预期的结果，比如值不存在或解析不匹配。

```rust
// Good: The cause of the failure is obvious (integer overflow). No further
// details could be reasonably provided.
fn checked_add(a: u32, b: u32) -> Option<u32> { ... }
```

**可恢复的失败用 `Result`**，前提是调用方需要上下文才能处理错误。这类错误常由外部因素（I/O、网络）造成，属于「无法避免」的错误，即使实现完全正确，也无法靠事前检查防止。不过调用方能合理预期错误的种类，文件相关的函数可能因 I/O 错误而失败。错误细节让调用方区分失败模式并恰当地恢复。

```rust
// Good: The caller needs to know *why* it failed (NotFound vs PermissionDenied).
fn open_file(path: &Path) -> Result<File, io::Error> { ... }
```

**报告 bug 和被违反的不变量用 `panic!`。** 这类错误是可避免的：程序少了一处检查，在不满足前置条件的情况下调用了某个操作。这类缺陷必须在代码里修掉，不能留到运行期处理，虽然用 `catch_unwind` 也许能做粗粒度的兜底恢复。

```rust
// Good: Panics if the invariant (index must be in bounds) is violated.
// This indicates a bug in the caller's logic.
impl<T> MyVec<T> {
    pub fn remove(&mut self, index: usize) -> T {
        if index >= self.len() {
            panic!("index out of bounds");
        }
        // ...
    }
}
```

注意：有些代码库可能选择完全不用 panic，连被破坏的不变量也要求通过 `Result` 报告。

例外：

- 面向开发者的二进制程序，对非致命错误可以用 panic。
- 测试里的断言可以用 panic。

## 类型

### newtype 与类型别名

以下情况用 [newtype](https://doc.rust-lang.org/rust-by-example/generics/new_types.html) 而不是类型别名。

- 你要定义的类型有值得注意的语义差异。
- 这个类型值得有自己的一套 API。
- 你希望以后能换掉底层类型，尤其是你控制不了这个类型的所有用法时。
- 为了类型安全：这些类型很容易被搞混。例如 `Date` 类型可以在内部计算中用 newtype 区分 `Day`、`Month`、`Year` 数字。

### 优先用带名字段，而不是元组或非 newtype 的元组 struct

优先使用带名字段的类型，不用元组，因为元组下标（`.0`、`.1`……）很快就会让人看不懂。

例外：

- newtype 元组 struct，即只有一个字段的元组 struct。
- 非常局部的场景，几乎不可能产生混淆。

## trait

### 需要时再加 trait 实现

一般规律是：底层库代码应主动预判使用者的需求，而应用代码等有需要时再加 trait impl。

### 实现标准库已有的 trait，而不是自定义方法

如果某个方法与标准库某个 trait 的用途和行为一致，就实现那个 trait。例如不要在 `Foo` 上写 `fn from_str(&str) -> Self`，而应 `impl FromStr for Foo`。

为了便于发现，同时保留方法本身和 trait impl 也可以接受。

背景可参考 Clippy 的 [`should_implement_trait`](https://rust-lang.github.io/rust-clippy/master/index.html#should_implement_trait)，里面有[可实现的 trait 清单](https://github.com/rust-lang/rust-clippy/blob/928349795f9f28f54e69bd0f0ffeed33de5e272a/clippy_lints/src/methods/mod.rs#L3940-L3971)。

### 能用 `#[derive()]` 就用

能用 `#[derive()]` 表达的手写实现，应当避免。

### 泛型还是 `dyn Trait`

在库里，函数参数优先接受泛型（`T: Trait` 或 `impl Trait`），而不是 `dyn Trait`。

例外：

- 代码体积敏感的场景。

依据：

- 效率
  - 多一层间接：创建 `dyn Trait` 要设置胖指针，每次调用该 trait 上的方法都要查一次 vtable。
  - 函数接收 `dyn Trait` 时，编译器无法做某些在泛型版本上能做的优化，例如内联对 trait 方法的调用。
- 有些 trait 不是 [`dyn` 兼容](https://doc.rust-lang.org/reference/items/traits.html#dyn-compatibility)的。例如带泛型函数、带没有 `self` 参数的关联函数，或者带返回 `Self` 的函数，这样的 trait 都不 `dyn` 兼容。

### 何时定义 trait，何时写固有实现

只在以下目的下定义 trait。

- 支持泛型编程，即在泛型函数和类型的约束里用 `T: Trait`。
- 接受或返回 `impl Trait`、`dyn Trait`。
- 定义 extension trait，但也要看 extension trait 一节的注意事项。

其他所有「想给某个类型加功能」的场景，都用[固有实现](https://doc.rust-lang.org/std/keyword.impl.html#inherent-implementations)。

不要仅仅为了组织代码而用 trait。

### extension trait

[extension trait](https://rust-lang.github.io/rfcs/0445-extension-trait-conventions.html) 是给别的 crate 里的类型加方法的 trait。

它与其他 trait 的区别在于唯一目的就是给类型加方法，并不打算用于泛型（`T: Trait`、`impl Trait`）或动态分发（`dyn Trait`）。为表明这一点，extension trait 的名字要带 `~Ext` 后缀，例如 `ForeignTypeExt`。

一般情况下，原类型归谁所有，extension trait 也该归谁所有。

例外：

- 预期会广为人知、能带来显著价值的扩展方法，例如基础库或框架里的。

注意：这条规则只针对 extension trait。把 trait 定义为输入 trait（例如 `DateLike`），再为一堆外部类型实现它，是相当常见的做法。

示例：

```rust
extern crate foreign_crate;
use foreign_crate::ForeignType;

trait ForeignTypeExt {
  fn additional_method(&self);
}

impl ForeignTypeExt for ForeignType {
  fn additional_method(&self) { ... }
}
```

也可以给所有实现了某个外部 trait 的类型定义 extension trait。这实际上等于给那个外部 trait 加默认方法：

```rust
extern crate foreign_crate;
use foreign_crate::ForeignTrait;

trait ForeignTraitExt {
  fn additional_method(&self);
}

impl<T: ForeignTrait> ForeignTraitExt for T {
  fn additional_method(&self) { ... }
}
```

依据：当 extension trait 和被扩展的类型同属一个团队时，这条规则有助于避免基础类型与 extension trait 之间、或者两个 extension trait 之间的方法名冲突。

### 重要 trait 的具体指引

- **带公开字段的类型**：考虑实现它所有子字段都实现了的 trait。
- **错误类型**：尽可能实现 `Copy`。`Copy` 类型更易管理和传递，因为可以按值传递而不移动所有权。做不到的例子：错误里必须包含 `String` 这类非 `Copy` 字段。
- **`Copy`**：只要可以相当有把握地判断该类型将来仍然是 `Copy`，就实现。
- **`Clone`**：多数类型都应实现 `Clone`，除非它们代表某种外部资源。
- **`Default`**：如果类型实现了 `new()`，或者本来就有默认状态，就实现 `Default`。背景见 Clippy 的 [`new_without_default`](https://rust-lang.github.io/rust-clippy/master/index.html#new_without_default)。
- **`PartialEq`** / **`Eq`**：想让使用者用 `==` 运算符时，优先实现 `PartialEq` 而不是 `Eq`。真去实现 `Eq` 时，注意它还额外要求自反性，细节见 <https://doc.rust-lang.org/std/cmp/trait.Eq.html>。
- **`PartialOrd`** / **`Ord`**：想让使用者用 `<` 或 `>` 运算符时，优先实现 `PartialOrd` 而不是 `Ord`。真去实现 `Ord` 时，注意它要求全序，细节见 <https://doc.rust-lang.org/std/cmp/trait.Ord.html>。
- **Map 的 key**
  - 如果你判断这个类型很可能被用作 map 的 key 或者用于缓存，就实现 `Hash` 和 `Eq`。
  - 此外，如果该类型有明确的全序，就实现 `Ord`，以及它需要的其他 trait。

### 重要的 `From` 实现要配套显式构造函数

如果一个类型有一个重要的 `From` impl，且预期它是构造该类型的主要方式之一，那就再加一个固有方法 `::new()`、`::new_from_foo()` 或 `::from_foo()`。

### 选项 struct 应实现 `Default`

全公开字段、主要用作函数「一堆选项」的 struct，应实现 `Default`。

依据：这样才能方便地用 struct 更新语法，例如 `Struct { a: 0, ..Default::default() }`。

## 并发

### 处理 poison

绝不要为了看里面的内容而进入已经 poison 的 mutex，不管用例看起来多诱人。

### 不要用 `async` / `.await` [chrome]

Chromium 里不要用 `async` / `.await`。

### 不要通过 Rust 标准库起新线程 [chrome]

在 Chromium 里，优先用 sequence 而不是 thread。

### 用 `fuchsia_sync::Mutex` [Fuchsia]

用 Fuchsia 的 mutex 类型，而不是 `std::sync` 或 `parking_lot` 里的。

## 宏

考虑如何表达一个 API 时，按以下顺序优先。

- 常规的 Rust 函数、类型、trait、对象和 module。尽可能避免宏、代码生成和元编程。
- `macro_rules!` 风格的宏。
- 其他代码生成手段，例如 `genrule`。
- `proc_macro` 宏。

决定要用宏或代码生成时，请权衡收益和代价。

- IDE、Code Search 等开发工具对用了宏的代码支持得更差。
- 宏会造出语言的「方言」，让工程师跨代码库工作时更难。
- 大规模重构更难做、成本更高。

依据：**优先用非宏设施**。宏会造出语言的方言，让工程师跨代码库工作时更难。读代码的人看到宏调用时，能对这段代码做的假设比不用宏时更少。宏比常规 Rust 代码更难写对。

**简单的代码生成用 `macro_rules!`**。Rust 宏作用在 AST 上，因此比文本层面的代码生成更不容易碎。

## 命名

### 方法的命名

方法的命名遵循 Rust 标准库的风格。另见 Comprehensive Rust 课程里关于[命名约定](https://google.github.io/comprehensive-rust/idiomatic/foundations-api-design/predictable-api/naming-conventions.html)的指引。

具体考虑：

- 用 `as_...()`、`to_...()`、`into_...()` 这类前缀，并配合相应的 `self` 约定。另见 Rust API Guidelines 的[这一节](https://rust-lang.github.io/api-guidelines/naming.html#ad-hoc-conversions-follow-as_-to_-into_-conventions-c-conv)和 Clippy 的 [`wrong_self_convention`](https://rust-lang.github.io/rust-clippy/master/index.html#wrong_self_convention)。

### 生命周期的命名

生命周期应当有描述性的名字，尤其是类型上的生命周期。

例外：

- 像 `Cow` 这种极为通用的抽象里的类型生命周期。
- 匿名生命周期（`'_`）能用就用。
- 单字符生命周期在只是表达方法输入与输出的关系，或者局部需要高阶生命周期约束（`for<'a>`）时可以用。这样局部的生命周期最多两个，需要更多时，强烈建议改用描述性的名字。

### 泛型参数的命名

泛型参数用短名字，单字符或多字符皆可，要与它代表的种类相关。单字母泛型可以，但选的字母应多少提示对象的类型，最好取自最重要的 trait bound。

泛型处于相对不受约束的语境时，用 `T` 或 `U` 没问题，也就是这个 API 打算配合大多数类型使用，例如 `Vec<T>`。

### extension trait 的命名

给 extension trait 命名时，名字要带 `~Ext` 后缀，例如 `ForeignTypeExt`。

### 初始化函数的命名

初始化函数按以下指引命名。

- 构造函数：用 `new()`；有多于一个时用 `new_with_foo()`。构造函数返回 `Result` 时，用 `try_new()`。
- 值到值的转换：用 `from_foo()`，并配一个相应的 `From` impl。什么样的操作算值到值的转换，见[这里的说明](https://doc.rust-lang.org/std/convert/trait.From.html#when-to-implement-from)。

### 避免缩写

不要用项目外的人不太可能知道的缩写，尤其是首字母缩略词和首字母连读词。不要靠删掉单词中间的字母来缩写。

另见 [Google C++ Style Guide](https://google.github.io/styleguide/cppguide.html#General_Naming_Rules)。

例外：

- 维基百科上常见的缩写。
- 项目外的人不太可能混淆的缩写，例如 `IpAddr`。这由你和审查者判断。总体而言，仍应偏向不做缩写。

## 何时写文档、怎么写

给公开 API 加文档注释，可以用 `missing_docs` lint 帮忙检查。

文档注释的最佳实践：

- 考虑加示例。不必每个函数都有示例，但要在某处用示例覆盖足够多的功能，让人了解这个 crate 怎么用。
- 因输入格式不对而可能 panic 的函数，一定要把 panic 的情况写进文档。
- 对 unsafe 函数和 unsafe trait，把不变量写清楚。
- 用大小写和标点。
- 不要解释编程语言的基础知识。例如不要这样写：

```rust
struct MockFileSystem { ... }

/// A mock implementation of the FileSystem trait, intended to be used in unit tests.
impl FileSystem for MockFileSystem
```

例外：

- 注释应当说出代码本身没说的事。如果没什么有见地的可写，宁可省掉注释，也不要把函数名拿来换个说法重复一遍。例如不要这样写，这种情况下给 lint 加 `allow` 就行：

```rust
/// Removes an element.
pub fn remove_element() -> Element {}
```

- 一般可以不给单个 enum 变体写文档，尤其是名字本身已经说清楚的时候。

**文档注释怎么写：**

- 用 `///` 注释说明其后的项，例如函数、struct、enum、trait 和类型别名。
- 用 `//!` 注释说明 module 或库本身。这类注释放在文件顶部。
- 遵循[官方 Rust Style Guide 中关于 doc comment 的规则](https://doc.rust-lang.org/nightly/style-guide/#doc-comments)。
- 用 Markdown 语法。
- 非文档性质的注释用普通注释语法（`//`），例如实现说明、对使用者没意义的 TODO、被注释掉的源码等。
- 优先用 `///` 和 `//!` 注释直接写文档，而不是用宏生成文档。这样在查看或修改源码时，文档就是可读的。

把文档注释（`///`、`//!`）和普通注释（`//`）混着用是可以的，甚至是鼓励的。如果你有一件事要公开说明，另有一件事要作为实现注释写下来，那就两种都用。例如：

```rust
/// Finds the first `FooItem` with the given `name`, or `None` if not present.
// TODO: example.com/12345 - `name` should be &str, not String.
pub fn get_named(items: &[FooItem], name: String) -> Option<&FooItem> {...}
```

依据：许多语言，但不是所有语言，对文档注释和实现注释用了不同的注释约定，例如多写几个 `*`。Rust 和 Python 的特别之处在于：它们不只是约定不同，语法本身就完全不同。这对 Rust 生态有实在的好处。

- 文档注释能被工具消费，包括 `rustdoc` 这类文档生成器、IDE 功能和 Kythe。
- 文档注释有标准的结构和格式规则（Markdown），因此在这些场合能出现富文本。
- 用错文档注释语法会被 lint 出来，例如把它用在表达式上而不是可文档化的项上，文档错误能早发现。没有 lint 报错，就意味着文档注释一定对文档工具可见，这消除了文档流程中一部分不确定和不可预测性。
- 文档注释是 AST 的一部分，因此宏可以产生和消费它们，包括 `macro_rules!` 宏和过程宏。

## Rust 的其他特性

### unsafe 代码

不要写 unsafe 代码，除非没有别的办法用安全代码实现同样的功能。

如果确实要写 unsafe 代码：

- 把 unsafe 代码封装进安全的抽象里，并尽可能与业务逻辑隔离。理想情况下，unsafe 代码应放在单独的 crate 里，除标准库外依赖很少。
- 加一条以 `SAFETY:` 开头的安全注释，说明这段代码为什么是正确的。
- 给 unsafe 代码加技术理由。视情况，这可以是针对单个 unsafe 块的理由，也可以是覆盖整个文件或构建 target 的一般性理由。理由是这些问题要答得上来：
  - 这段代码为什么没有写成等效的安全写法？
  - 如果理由是性能，有没有 benchmark？

### 不用不稳定特性

不要用不稳定特性（unstable feature）。

例外：

- Android 嵌入式编程可能需要用到某些不稳定特性。启用需要评审，评审是为了帮忙寻找替代方案，但正确构建产物绝对必需的特性一般会获批。
- Chrome 的风格裁决者可以为整个代码库一次性批准一小批特性。通常只批准那些有明确稳定路线的特性。
- Fuchsia 见[这里的指引](https://fuchsia.dev/fuchsia-src/development/languages/rust/unstable)。

### getter 与 setter

getter 和 setter 的写法与命名遵循以下指引。

- `foo()`：getter，返回 `&T`；若 `T: Copy`，也可以按值返回 `T`。
- `foo_mut()`：getter，返回 `&mut T`。
- `take_foo()`：getter，把值「清空」并返回旧值，清空指置为 `None` 或别的默认状态。
- `set_foo()`：setter，按值接收 `T`。
- `with_foo()` / `with_mut_foo()`：通过闭包访问的 accessor，调用形如 `object.with_foo(|foo| frob(foo))`。细节在下文交代。
- `replace_foo()`：setter，返回旧值。

示例：

```rust
impl Stuff {
   fn foo(&self) -> &Foo { ...  }
   fn foo_mut(&mut self) -> &mut Foo { ... }

   /// Sets "baz" property to `None` and returns the old value.
   fn take_baz(&mut self) -> Option<Baz> { ... }

   fn set_foo(&mut self, foo: Foo) { ... }

   /// Calls `f` with a borrow of the "bar" property.
   /// Returns the return value of `f`.
   fn with_bar<R>(&self, f: impl FnOnce(&Bar) -> R) -> R { ... }

   /// Calls `f` with a mutable borrow of the "bar" property.
   /// Returns the return value of `f`.
   fn with_mut_bar<R>(&self, f: impl FnOnce(&mut Bar) -> R) -> R { ... }

   /// Sets "foo" property to `foo` and returns the old value.
   fn replace_foo(&mut self, foo: Foo) -> Foo  { ... }
}
```

#### 关于接受闭包的 accessor

接受闭包的 accessor（`.with_foo()`）通常这样调用：`object.with_foo(|foo| do_something_with(foo))`。以下情况用它们是好选择。

- 属性被包在内部可变性包装里，例如 `Mutex` 或 `RefCell`。这种机制需要把对属性的访问限制在一个作用域内，闭包正好提供了这个作用域。这通常比直接返回实现该作用域的 RAII 对象更好，例如直接返回 `MutexGuard<T>`，因为后者会泄漏实现细节。
- 属性改动后需要做后续工作或校验，而 `set_foo()` 用不了，例如属性类型克隆代价高，或者根本不能克隆。

`with_foo()` accessor 往往允许闭包返回值，并通过从 `with_foo()` 返回把它转出去。

如果你需要两个接受闭包的 accessor，一个只读、一个可变，通常命名为 `with_foo()` 和 `with_mut_foo()`。否则，`with_foo()` 也常用于会修改值的 accessor。

### 配套的 API 一起实现

实现了 `len()`，就一并实现 `is_empty()`。背景见 Clippy 的 [`len_without_is_empty`](https://rust-lang.github.io/rust-clippy/master/index.html#len_without_is_empty)。

### 不要访问不属于自己的 `#[doc(hidden)]` 项

把标了 `#[doc(hidden)]` 的项当作私有的。除非代码是你自己的，否则不要访问。

### 谨慎使用 `const` 函数

只有当预期这个公开函数将来仍然是 `const` 时，或者你能承诺它变化时帮助调用方迁移，才把它标为 `const`。

依据：把 `const` 函数改成普通函数是破坏性改动。

### 不要为非数学目的重载运算符

运算符重载用于它原本的数学或逻辑用途，不要只为让代码更短而用，也就是不要当作「语法糖」。

### 公开暴露的 enum 加 `#[non_exhaustive]`

如果 enum 是被其他团队使用的公开 API 的一部分，就标 `#[non_exhaustive]`。

例外：

- 这个 enum 永远不会变。例如：
  - 描述既有本体论的 enum，例如 `enum Color { Red, Green, Blue }`。
  - 只有两个状态、本可用 bool 的 enum，例如 `enum Visibility { Visible, Hidden }`。
- 这个 enum 将来**可能**变，但你承诺用 LSC 修掉由此产生的破坏。

背景见 Clippy 的 [`exhaustive_enums`](https://rust-lang.github.io/rust-clippy/master/index.html#exhaustive_enums)。

依据：给 enum 标 `#[non_exhaustive]` 会迫使使用者在 `match` 时写通配分支（`_ => ...`）。这样将来加变体时，代码仍能编译。

这条规则主要对跨团队使用的 enum 重要，因为破坏的范围可能很大。只用了几次的 enum 造不成大范围破坏，可以不管这条规则。

### 带公开字段的公开 struct 加 `#[non_exhaustive]`

带公开字段、且属于其他团队使用的公开 API 的 struct，应标 `#[non_exhaustive]`。

例外：

- struct 的字段不太可能变，例如因为它们在描述既有的本体论（如一个 Rectangle 类型），或者审查者能确信它们不会变。
- 字段将来**可能**变，但你承诺用 LSC 修掉由此产生的破坏。
- 你想让使用者能用函数式记录更新（FRU）的 struct 初始化语法，例如 `Person { name: "foo", ..Default::default() }`。

依据：给一个全公开字段的 struct 加新字段，哪怕加的是私有字段，都是破坏性改动，因为调用方无法再在 struct 字面量里写出所有字段。

`#[non_exhaustive]` 的 struct 无法用 struct 字面量语法构造，同一 crate 内的代码除外。这样就能在不破坏使用者的前提下加新的私有字段。

这条规则主要对跨团队使用的 struct 重要，因为破坏的范围可能很大。只用了几次的 struct 造不成大范围破坏，可以不管这条规则。

### 函数上的 `#[must_use]`

以下情况给函数加 `#[must_use]`。

- 调用方忽略返回值就无法正确使用这个函数，包括 `HashMap::get()` 这类纯函数，即无副作用的函数。
- 返回值表示错误，或者表示关于函数行为的关键信息。如果返回类型本身已标 `#[must_use]`，例如 `Result` 就是，函数不必再标。

### 类型上的 `#[must_use]`

如果一个类型会被那些「按上面的规则本该标 `#[must_use]`」的函数返回，就给这个类型标 `#[must_use]`。

示例：

- 类型是错误类型，类似 `Result` 或 `StatusOr`。
- 类型表示惰性求值的计算。也就是调用函数本身什么也没做，必须去取返回值才会产生期望的副作用。

### 不要在 `main()` 之前运行代码

不要让代码在 `main()` 之前运行，例如不要用 [ctor crate](https://docs.rs/ctor/latest/ctor/) 之类的技术。

## 实现层面的注意事项

### 不要过度依赖类型推断

补上足够的显式类型，让熟悉该代码库的人能看出被推断出来的类型是什么。

优先把类型加在变量声明上，而不是写成 [turbofish](https://doc.rust-lang.org/reference/glossary.html#turbofish)。如果编译器逼你写 turbofish，一般加个 `_` 推断标记就可以。

特别建议补类型的场合：

- 调用返回类型为泛型的方法时，例如 `.into()` 或 `.parse()`。
- 取复杂迭代器链的结果时。

### 优先用模式匹配，而不是先检查再 unwrap

输入数据已经保证不会 panic 时，就不要再用可能 panic 的操作。例如不要对已知有效的值用 `Option::unwrap`，而用模式匹配向编译器证明正确性。

```rust
// Good: The match arm proves to the compiler that `x` is `Some`.
// A panic is obviously not possible.
if let Some(value) = option {
    use_value(value);
}
```

```rust
// Bad: Correctness of `unwrap` relies on a runtime check that `option` is `Some`.
if option.is_some() {
    use_value(option.unwrap());
}
```

### 优先用 `expect` 而不是 `unwrap`

如果不变量无法在类型系统里表达而必须 panic，优先用 `expect` 而不是 `unwrap`，把原因写出来。

### `match` `non_exhaustive` enum 时不要省掉分支

对 `non_exhaustive` 的 enum 做 `match` 时，优先把所有变体列出来。

如果你不关心某些变体，把它们放进通配分支。如果你**只**关心特定的变体，用 `if let` 或 `let … else {}`。

示例：

```rust
#[non_exhaustive]
pub enum Shape {
    Circle,
    Square,
    Triangle,
}
```

```rust
fn process_shape(shape: Shape) {
  match shape {
    Shape::Circle => println!("It's a circle"),
    Shape::Square => println!("It's a square"),
    // Triangle and any future variants don't require any actions.
    Shape::Triangle | _ => {}
  }
}
```

```rust
fn process_shape(shape: Shape) {
  if let Shape::Circle = shape {
    println!("It's a circle");
  }
}
```

```rust
fn process_shape(shape: Shape) {
  match shape {
    Shape::Circle => println!("It's a circle"),
    _ => {}
  }
}
```

例外：

- 你只关心特定变体，**并且** `match` 比 `if let` 更清晰。

### 断言要带上上下文

有些断言本身就说明白了，但许多断言需要额外上下文：说明为什么这个断言应当成立，或者是什么导致它不成立。用 `assert!` 的可选格式串参数传达这些上下文。

任何时候都应考虑加上下文，尤其是以下情况。

- 你正想着给这条断言加注释。改用格式串，好处是它会出现在日志里。
- 你预期断言失败会被使用者看到。这时人能读懂的说明比 Rust 表达式更有用。
- 打出某个值有助于理解断言为什么失败。
- 要说明断言失败意味着：
  - 客户端用错了 API，即应当改变用法，还是
  - 实现里有 bug，即客户端应当报 bug。

示例，说明断言为什么应当成立：

```rust
    assert!(
        values.is_sorted(),
        "`values` is populated from a `PriorityQueue`, so we expect it to be sorted"
    );
```

打出值，说明断言为什么失败：

```rust
assert!(refund > 0, "Refund must be positive, got {refund:?}");
```

指出 API 被误用：

```rust
impl Database {
    ...

    fn execute_query(&self, query: &str) {
        assert!(self.stream.is_some(), "Call connect() before executing queries");
    }

    ...
}
```

不要用上下文串把条件重复一遍：

```rust
assert!(values.is_sorted(), "values should always be sorted");
```

### 直接循环更清楚时，不要用迭代器组合子链

不要以损害可读性的方式用组合子链。具体地说：

- 不要写又长又复杂的组合子链。
- 不要在 `for` 循环头部构造组合子链。而是把链赋给一个变量，再在 `for` 循环里消费这个变量。
- 不要用 `Iterator::for_each`，除非你确信有充分理由。`for` 循环通常更好读。

对较短的链，或者组合子本身承担了大量逻辑、否则就得在对应的 `for` 循环里写出来，组合子**确实**更好。

示例：

复杂的组合子链。下面这条链不好读，因为它带条件判断并修改外部状态：

```rust
let mut error_count = 0;
let _processed_items: Vec<_> = items
    .into_iter()
    .map(transformation_that_may_fail)
    .map(|result| {
        if result.is_err() {
            error_count += 1;
        }
        result
    })
    .filter_map(Result::ok)
    .collect();
```

改成 `for` 循环更好读：

```rust
let mut error_count = 0;
let mut processed_items = Vec::with_capacity(items.len());

for item in items {
    match transformation_that_may_fail(item) {
        Ok(val) => processed_items.push(val),
        Err(_) => error_count += 1,
    }
}
```

不要在 `for` 循环头部构造组合子链：

```rust
for bug in bug_descriptions
    .iter()
    .filter_map(|description| parse_bug_description(description).ok())
    .filter(|bug| bug.priority <= Priority::P1)
{
    assign_bug(bug);
}
```

而是把组合子链赋给一个变量。这样更干净，变量名也说明了这条链在做什么：

```rust
let urgent_bugs = bug_descriptions
    .iter()
    .filter_map(|description| parse_bug_description(description).ok())
    .filter(|bug| bug.priority <= Priority::P1);

for bug in urgent_bugs {
    assign_bug(bug);
}
```

什么时候组合子链更好。下面这个例子，用组合子链更好：

```rust
let threshold_exceeded = values.iter().any(|&v| v > threshold);
```

对应的 `for` 循环更难读，而且把 `any()` 里已有的逻辑重新写了一遍：

```rust
let mut threshold_exceeded = false;
for v in values {
  if v > threshold {
    threshold_exceeded = true;
    break;
  }
}
```

### 不要调用 `panic::catch_unwind`

第一方 Rust 代码里禁止使用 `panic::catch_unwind`。

例外：

- 作为纵深防御手段可以接受，前提是任何时候都不**依赖**它来保证任何性质。已经在努力避免 panic 的代码库，可以选择给关键入口套一层 `catch_unwind` 恢复机制，以防有 panic 漏过去。代码作者必须让审查者相信：该代码库已经在尽力避免 panic。这个例外只适用于可能以 `panic=unwind` 运行的代码，因此不适用于 Chrome、Android、Fuchsia。

依据：Rust 代码可能用在许多环境里，而 `panic::catch_unwind` 只在 `panic=unwind` 的环境下正确工作。生产二进制最终用哪种 panic 策略尚未确定，但 Chrome、Android 和 Fuchsia 都要求 `panic=abort`。

### 字符串拼接与替换优先用 `format!` / `write!`

以下情况优先用 `format!()` 和 `write!()`，而不是别的做法。

- 拼接两个以上字符串。例如用 `format!("{a}{b}{c}")`，而不是 `a + b + c`。
- 对字面量字符串做替换，而不是用 `str::replace`。

依据：

- 相比用 `+` 拼接字符串，`format!` / `write!` 需要的分配更少。
- 优先用标准格式串，而不是自己发明一套模板语法。

## 按代码库选用测试框架

多数代码库用自己的测试框架，而不是 `#[test]`。

- [Chrome] 用 [rust_gtest_interop](https://source.chromium.org/chromium/chromium/src/+/main:testing/rust_gtest_interop/)。这样 Rust 测试可以集成进 C++ 测试二进制。
- [Fuchsia] 用 `#[fuchsia::test]`。详见[这里的说明](https://fuchsia.dev/fuchsia-src/development/languages/rust/testing.md)。

## 与本仓库的关系

这份材料是外部参考，摆在这里是为了给「我们的 Rust 写法」找一个参照系。逐条对照下来分三类。

已经在做的：

- **薄入口**：`lib.rs`、`mod.rs` 只放模块声明和 re-export，正是原文「不要在非 leaf module 里实现 API」。
- **enum 代替 bool**：参数用途不明显时用 enum，不写 `foo(false)` 这种调用。
- **`expect` 优于 `unwrap`**，并且 `expect`、`unwrap`、`panic` 旁边必须写清为什么不会出问题，比原文更进一步。
- **注释只说代码没说的**，与原文「不要重复函数名」一致。
- **不用 glob import**、**一条 `use` 只导一个 module**。

还没做的：

- 跨团队使用的公开 enum、带公开字段的公开 struct 加 `#[non_exhaustive]`。
- getter / setter 的命名体系：`foo_mut()`、`take_foo()`、`with_foo()`、`replace_foo()`。
- 断言带上下文串，现在多数断言只有条件，没有说明失败意味着什么。

不适用的：

- **禁 `async` / `.await`**、**禁 `Rc` / `Arc`**：这两条挂在 `[chrome]` 下，前提是 Chromium 用 sequence 代替 thread、单个进程独占数据。我们多个客户端共享同一个内核，`Arc` 是设计前提，async 按需使用。
- **Chromium 的平铺文件布局与「优先拆小 crate」**：同样是 `[chrome]` 规则，服务于超大代码库的并行编译和构建缓存。我们的 crate 划分按层来定，一个概念一个文件，这两种划分依据不同，不照搬。
