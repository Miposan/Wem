//! shared — 被两个以上工具共用、谁也不属于的概念。
//!
//! 判据：两个工具都要用它，而它自己不该认识任何工具。只有一个工具用的东西
//! 留在那个工具的文件里；通用的基础设施在 layer。

pub(crate) mod paths;
pub(crate) mod source_disclosure;
pub(crate) mod web_http;
