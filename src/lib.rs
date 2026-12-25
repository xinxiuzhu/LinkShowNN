//! 多站点链接解析插件。配置保存后刷新运行快照，进行中的后台任务沿用已有参数。
//!
//! 每个业务模块对应一个目录：plugin 装配宿主资源，config 声明配置；
//! resolver 解析各平台，render 生成卡片，download 下载媒体，delivery 发送消息；
//! live 管直播订阅，runtime 编排处理流程。目录职责见 docs/STRUCTURE.md。

mod auth;
mod config;
mod delivery;
mod download;
mod live;
mod plugin;
mod render;
mod resolver;
mod runtime;

pub use plugin::LinkShowNN;

nuono_plugin::register_plugin!(LinkShowNN);

#[cfg(test)]
mod lifecycle_tests {
    use super::*;
    #[test]
    fn plugin_factory_describes_linkshownn_metadata() {
        let plugin = nuono_create_plugin();
        let descriptor = plugin.describe();
        assert_eq!(descriptor.id, "LinkShowNN");
        assert_eq!(descriptor.version, env!("CARGO_PKG_VERSION"));
        assert_eq!(descriptor.effective_service_policy().prefix, ["url"]);
        assert_eq!(
            descriptor.effective_service_policy().auto_listen_enabled,
            Some(true)
        );
        assert!(descriptor.message_listener.is_some());
        assert_eq!(descriptor.subscription_topics.len(), 1);
        assert_eq!(descriptor.subscription_topics[0].topic, "bilibili-live");
        assert_eq!(
            descriptor.subscription_topics[0].mode,
            nuono_plugin::SubscriptionTopicMode::Subject
        );
    }
}

#[cfg(test)]
mod sdk_configuration_contract {
    #[test]
    fn declared_configuration_is_valid() {
        let plugin = super::nuono_create_plugin();
        nuono_plugin::config_validation::validate_config_fields(&plugin.describe().config_fields)
            .unwrap();
    }
}
