//! 帮助、运行状态及命令注册。

use std::sync::{Arc, Mutex};

use anyhow::Result;
use nuono_plugin::{CommandHandler, prelude::*};

use crate::runtime::state::RuntimeState;

struct InfoHandler {
    state: Arc<Mutex<RuntimeState>>,
    help: bool,
}

#[async_trait]
impl CommandHandler for InfoHandler {
    async fn handle(&self, bot: &Bot, event: &Event<'_>, _data: MatchData) -> Result<()> {
        if self.help {
            let prefix = match event.command_prefix().trim() {
                "" => "url",
                configured => configured,
            };
            bot.send(format!(
                "LinkShowNN 支持：B站、AcFun、抖音、快手、小红书、Twitter/X、网易云音乐、QQ音乐、库街区、腾讯频道。\n自动监听开启时直接发送链接或分享卡片即可解析；也可发送命令前缀和链接（例如 {prefix} https://www.bilibili.com/video/BV…），或回复含链接的消息并发送 {prefix}。\n管理员命令：{prefix}状态 / {prefix}评论状态。\n超管全局评论开关：{prefix}开启评论 / {prefix}关闭评论。\n超管私聊扫码：{prefix}B站登录 / {prefix}网易云登录 / {prefix}QQ音乐登录。\n各平台还有登录状态、取消登录和清除登录指令。"
            ))
            .await?;
            return Ok(());
        }
        let snapshot = {
            let state = self
                .state
                .lock()
                .map_err(|_| anyhow::anyhow!("resolver state lock poisoned"))?;
            let config = state
                .live_config
                .snapshot()
                .unwrap_or_else(|_| Arc::new(state.config.clone()));
            let mut report = state.metrics.report(
                config.enable_media_download,
                config.concurrent_limit,
                config.user_cooldown,
            );
            report.push_str("\n分享页引擎: HTTP");
            report.push_str("\n抖音: API / 公开静态分享页");
            report.push_str(if config.render_cards {
                "\n解析回复: 图文卡片"
            } else {
                "\n解析回复: 原图文消息"
            });
            report.push_str(if config.show_comments {
                "\n评论展示: 开启"
            } else {
                "\n评论展示: 关闭"
            });
            report
        };
        bot.send(snapshot).await?;
        Ok(())
    }
}

pub(super) fn registered_commands(state: &Arc<Mutex<RuntimeState>>) -> Vec<Command> {
    let mut commands = vec![
        Command::new(
            "帮助",
            Arc::new(InfoHandler {
                state: state.clone(),
                help: true,
            }),
        )
        .alias("help")
        .description("查看 LinkShowNN 帮助")
        .block(true),
        Command::new(
            "状态",
            Arc::new(InfoHandler {
                state: state.clone(),
                help: false,
            }),
        )
        .alias("status")
        .description("查看 LinkShowNN 运行统计")
        .permission(PermissionLevel::GroupAdmin)
        .block(true),
    ];
    commands.extend(crate::live::commands(state));
    commands.extend(crate::config::commands(state));
    commands.extend(crate::auth::commands(state));
    commands
}
