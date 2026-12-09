//! 插件入口与运行期挂载实例。

mod commands;
mod lifecycle;

/// LinkShowNN 插件静态入口，负责声明元数据并在挂载时装配运行期资源。
#[derive(Default)]
pub struct LinkShowNN;
