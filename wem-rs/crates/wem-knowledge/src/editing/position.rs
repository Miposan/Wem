//! 把一个块放到哪里。插入和移动都用它。

/// 把一个块放到哪里。
///
/// parent 是要挂进去的父块，不给就是文档根。after 和 before 是同一层里的锚点，
/// 都不给就排到最后。两个都给时 after 优先。锚点必须是那个父块自己的孩子。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Position {
    pub parent: Option<String>,
    pub after: Option<String>,
    pub before: Option<String>,
}
