# 代码结构

一个业务一个目录，目录内按职责分文件。文件树与 Rust 模块树一致，`mod.rs` 是模块入口；小模块可以在入口内实现，复杂实现拆到同目录的文件或子目录。

```text
src/
├── lib.rs              # 插件注册
├── plugin/             # 宿主装配、生命周期、帮助与状态命令
├── auth/               # 平台登录命令、二维码与数据库私有凭据
│   ├── bilibili/       # B 站官方扫码协议、会话、凭据校验
│   ├── music/          # 音乐平台共用的扫码任务、回执、取消和凭据模型
│   ├── ncm/            # 网易云客户端二维码协议
│   ├── qqmusic/        # QQ 音乐 QQ 扫码与 OAuth 授权协议
│   ├── sessions.rs    # 串行化各平台账号变更，保留其它平台会话
│   ├── store.rs        # 多平台共用的 Nuono 私有 secret 适配器
│   └── qr_image.rs     # 有界的黑白二维码生成
├── config/             # 默认声明、运行配置类型与加载
│   ├── default_config.rs # 配置结构体及默认值、说明、约束、网页控件
│   └── model.rs        # 配置加载、媒体目录选择
├── runtime/            # 消息处理流程、准入规则、冷却、统计和运行状态
├── resolver/           # 链接识别、平台路由、解析结果契约
│   ├── manager.rs      # 装配与路由
│   ├── adapter.rs      # 平台接口与分享页公共流程
│   ├── acfun/          # 公开 videoInfo 身份/分 P 校验、真实统计、HLS 选源
│   ├── bilibili/       # B 站链接、API、数据映射、评论及媒体候选
│   ├── douyin/         # 抖音 API、分享页、公开统计和评论
│   │   ├── video.rs    # 匿名移动 Feed 主备请求与作品 ID 校验
│   │   ├── playback.rs # 无平台水印播放源、高清请求及候选排序
│   │   └── desktop/    # 页面元数据、DOM 索引、评论及统计补充
│   ├── kuaishou/
│   ├── kurobbs/
│   ├── ncm/
│   ├── qqmusic/        # 官方歌曲详情、Vkey、短链和播放权限
│   ├── qq_channel/
│   ├── twitter/
│   └── xiaohongshu/    # PC/移动 HTTP 分享页与公开笔记状态
│       ├── state.rs    # 内联状态解析及笔记 ID 绑定
│       └── video.rs    # 原视频 key、MediaV2 和网页播放源候选
├── render/             # 素材准备、图像处理、文字与卡片渲染
│   ├── comments.rs     # 海报与图集共用的评论、配图和表情
│   ├── icons.rs        # 共用统计与评论点赞图标
│   ├── plain/          # 图集下方的统计与评论布局
│   └── poster/         # 视频、直播间与歌曲共用的封面海报布局
├── download/           # 队列预约、视频复用、图片与媒体下载、FFmpeg 合流
│   ├── reuse.rs        # 视频身份散列、共享下载与等待者取消
│   ├── video_store.rs  # 视频文件名缓存、原子改名与大小检查
│   ├── cache.rs        # 使用中文件租约、过期/超量媒体和旧 JSON 清理
│   ├── cleanup.rs      # 当前目录的定时过期和容量回收任务
│   ├── hls.rs          # 有限 TS 点播清单解析与无远程地址的本地清单
│   ├── images.rs       # 渲染素材与原图投递共用的有界图片获取
│   ├── gallery.rs      # 原图抓取及 SDK 图片编码
│   └── task/           # 后台调度及图文先发、媒体后发的顺序控制
├── delivery/           # 消息构造、回复目标、发送回执
└── live/               # 直播订阅命令、轮询和开播通知（基于宿主统一订阅能力）
```

`assets/` 保存内嵌字体和图标；`tests/fixtures/` 保存离线页面素材。

## 修改位置

- 增加或修复平台解析：修改 `resolver/<平台>/`；新增平台时在 `platform.rs` 声明平台，在 `manager.rs` 装配适配器。
- 调整解析结果里的封面、作者或评论：修改平台映射；共享数据结构位于 `resolver/card.rs`、`content.rs` 和 `media.rs`。
- 调整卡片样式：修改 `render/plain.rs` 或 `render/poster/`；图集统计位于 `render/plain/engagement.rs`，评论和统计图标位于 `render/comments.rs` 与 `render/icons.rs`；字体与 Emoji 位于 `render/text.rs`，图像解码和尺寸限制位于 `render/image.rs`。
- 原链接二维码位于 `render/link_qr.rs`，本地编码并保留完整分享参数。海报使用融入背景的浅色图案，普通卡片用深色图案，文案为“扫码查看原作品”。优先使用用户发来的原始链接，保留四模块空白区、整数模块和高纠错；过长或无效链接只省略二维码，不影响卡片。
- 调整视频下载：修改 `download/manager.rs`；HLS 清单校验和本地清单生成位于 `download/hls.rs`；发送顺序和后台取消位于 `download/task/`。
- 调整登录：修改 `auth/<平台>/`；`auth/commands.rs` 注册仅超管私聊命令，`auth/store.rs` 通过 SDK 私有 secret 接口访问宿主数据库，不新建业务表。B 站 Cookie 和刷新凭据整体存入 `plugin.LinkShowNN.bili_qr_session`，不进入配置文件、配置表单或日志；数据库及备份包含明文凭据。成功保存后替换解析器，取消或失败保留旧账号，清除恢复手动 Cookie 或匿名访问；刷新凭据当前不自动续期。
- 网易云、QQ 音乐扫码凭据分别放在 `ncm_qr_session`、`qqmusic_qr_session` 私有 secret 中，登录任务共用 `auth/music/`，平台协议不持有宿主状态。`auth/sessions.rs` 用同一把变更锁串行执行候选解析器构建、单平台存储及完整会话发布；B 站登录、清除也通过此入口，避免覆盖其它平台账号。重启读取三平台凭据，停用取消所有扫码任务。
- 调整默认配置或网页配置项：修改 `config/default_config.rs`。结构体用 `#[derive(nuono_plugin::ConfigSchema)]`，字段通过 `#[config(...)]` 同时声明默认值、分组、控件、选项和条件显示；SDK 负责生成 schema、补全默认值和解码列表，宿主通过 `Plugin::config_fields()` 生成表单。网页默认跟随字段声明顺序，无需手写 `order`；配置按通用配置、媒体下载、内容过滤、B站、AcFun、抖音、小红书、库街区、网易云音乐和 Twitter/X 连续分组，B站直播订阅也放在 B站组。QQ 音乐当前没有独立配置项，禁用入口在通用配置，扫码登录凭据由宿主数据库保存。`model.rs` 只保留加载和目录选择，`mod.rs` 只负责模块导出。

平台模块负责平台数据及媒体候选，共享下载器负责执行下载；消息流程负责协调解析、渲染和回复，渲染布局只接收卡片数据和已取得的素材。跨业务使用明确的入口和类型，生产模块使用显式导入；测试可以直接访问所属模块的内部实现。

平台解析只使用 HTTP/API 和静态分享页，不执行页面 JavaScript；卡片由 Rust 原生绘图生成。分享页可读取 HTML 中已有的内联状态，接口和静态页面没有取得作品数据时报告失败。插件不启用 SDK 的浏览器引擎。

网易云默认直连官方歌曲详情与 eapi 播放接口，`ncm_api_host` 默认留空；旧配置中的自部署地址仅在原生歌曲信息获取失败时作为备用，数据库中的 Cookie 不转发到该地址。预览依据返回的 `freeTrialInfo` 或真实播放时长判断，并在卡片及文件名中标记；不能仅凭 `fee` 推断是否完整。QQ 音乐请求官方详情与对应歌曲的 Vkey，仅接受匹配歌曲与文件的已授权播放 URL，不把试听专用地址或测试音频当作完整歌曲。

歌曲卡片与视频共用 `render/poster/` 的封面渐变背景、白字、圆角和原作品二维码。`CardPoster.cover_url` 指定专辑封面，`video_cover_url` 只标识视频；歌曲不伪装成视频或图集。歌曲详情保留专辑、时长、音质及试听/授权提示，没有歌手头像时显示文字占位，封面缺失则回退普通图文。

音乐二维码只内存发送，网易云使用音乐 App 扫码，QQ 音乐使用 QQ App 扫码授权。需要会员的歌曲以平台对该账号返回的权限为准；验证码、失效凭据或额外购买要求不会通过其它来源补造。命令为 `url网易云登录`、`urlQQ音乐登录` 及对应的“登录状态”“取消登录”“清除登录”。协议参考 [media-parser 音乐解析](https://github.com/ucmao/media-parser/tree/main/src/parsers)、[网易云维护者接口](https://github.com/neteasecloudmusicapienhanced/api-enhanced)、[QQMusicApi](https://github.com/L-1124/QQMusicApi)。

图集走纯文字与原图投递：1–3 张原图同消息发送，超过 3 张在 OneBot 群聊或私聊使用合并转发，最多 8 张；其它平台按其图文发送能力回退。独立封面、头像和评论配图不计入原图数量。发送确认仍先于视频，转发失败或未知回执不会重复投递或放行后续视频。`delivery/gallery.rs` 管文字及节点，`delivery/scoped.rs` 管停用取消。

媒体下载只保存并发送音视频本体，视频消息不指定 `thumb`，不生成配套 `.thumb.jpg` 文件。原站封面继续由图文渲染流程读取并用于海报。

`cache_cleanup_hours` 在媒体下载配置组声明，默认 24、范围 0–168，同时决定过期清理间隔、文件保留时间和视频缓存有效期；0 只关闭按时过期，命中不刷新文件时间。首次加载等待完整周期，热更新周期后重新计时。独立的 `cache_max_mb` 默认 2048、范围 0–1048576，0 不限制容量；界面单位 MB 按 MiB 计算，默认 2 GiB。容量按插件自有音视频文件合计，每分钟及媒体请求结束时检查，超出上限按最后修改时间淘汰最旧的闲置媒体，活跃文件允许暂时超限，配置热更新后生效。

插件停用或卸载取消清理任务；关闭媒体下载不影响已有文件清理。两种清理都只扫描当前媒体输出目录直属的 LinkShowNN UUID 命名音视频，跳过正在下载、等待投递或发送中的文件、子目录、符号链接和不匹配的文件。更换输出目录后仅清理新目录。

视频复用分为平台身份、共享下载和视频文件缓存三层。平台只声明首选源的作品、分 P 与实际流规格；缺少可靠身份时完整主 URL、音轨 URL 和 Referer 组成保守缓存键。`reuse.rs` 合并同一身份及策略的并发请求，本地缓存检查使用独立有界名额，未命中才预约网络下载队列，因此队列满不阻止已有视频复用。`video_store.rs` 将缓存键和大小写入完成视频的文件名，命中时只检查文件及其元数据，不生成 JSON 或计算整文件哈希。`cache.rs` 的租约覆盖校验、图文等待、媒体编码和发送回执。备用源成功默认不写首选身份；平台显式验证主备地址为同一实际流时，可共享缓存与进行中的下载。加载或修改清理配置时会清理当前目录直属的旧 JSON 索引，保留已有 MP4；旧视频首次重新下载后使用新文件名。歌曲不参与复用。详细语义及测试边界见 [视频缓存设计](VIDEO_CACHE.md)。

测试跟随所属业务，较大的测试集放在 `tests.rs`。内嵌素材通过 `CARGO_MANIFEST_DIR` 引用，目录移动不影响字体、图标和页面 fixture 的路径。

## 验证

在插件目录执行：

```bash
cargo test --locked --lib
cargo test --locked --test http_smoke
```

第二条使用本机 HTTP fixture 验证分享页请求、重定向、平台域名与 Cookie 边界，要求能够监听临时回环端口；它不访问实际平台或数据库。需要网络和外部环境的预览测试保持显式忽略。

## 抖音能力边界

抖音解析不启动外部浏览器，只读取接口与公开静态分享页。完整路由数据或经过作品 ID 验证的 DOM 才能生成回复；验证页、推荐作品与通用站点封面不冒充解析成功。原图、统计和评论仍按真实返回的数据映射，缺失时不补造。

普通视频优先请求移动 Feed 主备接口，只带作品 ID、`aid=1128` 和应用 User-Agent，不发送登录 Cookie 或请求签名；Feed 同时会返回推荐作品，必须匹配请求的作品 ID。图集优先使用公开 `slidesinfo` 接口。两种接口失败后再尝试网页详情与静态分享页；评论总数不代表取得评论正文。移动 Feed 请求参考 [media-parser 的实现](https://github.com/ucmao/media-parser/blob/main/src/parsers/douyin_parser.py)。

网页详情后备请求自动注册匿名 `ttwid`，并携带 `x-tt-argus: 1`。2026-10-23 实测缺少该请求头时返回 403 `Blocked by ArgusSecurityPlugin Uifid Not Found`，补齐后相同图文可匿名返回完整作品数据，无需登录 Cookie；此行为与 [MediaCrawler 的详情客户端](https://github.com/NanmiCoder/MediaCrawler/blob/main/media_platform/douyin/client.py)一致。网关规则可能变化，已有后备流程和作品 ID 校验继续生效。

抖音下载优先用 API 返回的真实视频 URI 请求官方 `play` 端点，参数为 `watermark=0`，`ratio` 随 `douyin_quality` 选择，备用为同一作品的播放源；只对已知官方播放端点规范化，不改 CDN 直链签名。请求档位不代表实际分辨率，鸣潮样本的 720P/1080P 已验证有效，360P/480P 请求仍得到1080P。主源实际尺寸未知时卡片写“请求NNNP”，不伪装为已确认画质。下载层最多尝试三个源，共用时间预算；超过配置大小限制后停止，不通过换源绕过限制。

小红书先读取桌面分享页的 H.264 播放源，失败后尝试移动分享页及原视频字段；保留 `xsec_token` 等分享参数，并严格选择 URL 对应的笔记。`originVideoKey`、MediaV2 和多个 CDN 源沿用平台签名，不承诺每个作品匿名可读。原始上传源可能使用 HEVC，桌面 H.264 有效时优先直接下载以避免转码；已知的带水印流不作为下载候选。B 站直接下载平台下发的 DASH 或单文件播放源，DASH 合流使用 `-c copy`，已有画面标志不会被去除。

小红书笔记身份匹配且含有效原图时，允许标题和正文为空；电脑端详情为空时可尝试同页已有的移动端笔记结构，显式 ID 冲突仍拒绝。电脑与移动请求失败日志分别保留原因链。`/404` 和登录重定向即使返回 HTTP 200，也属于访问失败；只记录数值平台错误码，不回显 `originalUrl`、`verifyMsg` 等参数，回复中区分平台不可访问与普通解析失败。有效电脑端内容不会因移动端补充失败而丢失。

B站公开视频接口的 `owner.face` 在匿名请求时也可返回 UP 主头像。卡片对 `hdslb.com` CDN 的无签名 `/bfs/face/` 头像选择 256×256 的 WebP 缩略图，避免 2048×2048 原头像超过现有 400 万像素上限而显示昵称首字母。封面和正文原图保持原地址；签名参数及未知头像域名不改写，下载与解码的安全预算不变。

B站 `/opus/<id>` 图文优先读取公开页面中绑定请求 ID 的完整 `__INITIAL_STATE__.detail`，按模块类型定位标题、作者、统计和正文段落；原图来自图片段落的 `pic.pics[].url`，保持作品顺序并进入图集投递。动态接口在可用时作为降级来源，仅解析当前作品的 `major.opus.pics` 或 `major.draw.items`；只有 `[图片]` 占位、未提供作品图的截断摘要不视为完整图文。头像、表情、推荐与转发内容不混入作品图片。旧 `/read/cv` 入口继续使用已有专栏基础信息接口。

库街区 `kurobbs/` 使用匿名 H5 请求头（`source`、`version` 与实例级随机 `devCode`），先校验业务成功状态，再读取 `data.postDetail` 并绑定请求帖子 ID。正文支持当前 `contentType` 块及旧 Quill JSON；原图按正文顺序去重，头像与封面不混入图集原图。作者头像取 `headCodeUrl`，发布时间取 `createTimestamp`，视频帖使用封面海报。

库街区视频通过官方 `refreshPlayCode` 获取请求级临时播放授权，再按 [阿里云 VID + PlayAuth 流程](https://www.alibabacloud.com/help/en/vod/user-guide/use-playback-credentials-to-play-videos)读取播放地址；授权和签名查询不进入卡片原始元数据或错误日志。仅选择与目标视频 ID 一致的未加密 MP4/HLS 视频流，`kurobbs_quality` 默认 `highest`（最高可用），也可选 1080P/720P/540P/360P。按真实尺寸的短边选档，兼容横竖屏；缺档时优先最近的较低档，无较低档则选最低可用档。实际尺寸与时长用于画质显示、大小/时长策略及缓存身份；请求不同档位但落到相同实际流时仍共用缓存。HLS 沿用下载器的有限 TS 点播检查与本地 FFmpeg 封装，播放信息失败时保留有效正文和封面。

Twitter/X 开启 `twitter_fx_enabled` 后读取 `FxTwitter` v2 帖子数据，按附件顺序投递原图；GIF 的 MP4 源经 FFmpeg 保持尺寸与完整帧序列转换为循环动图，走图集图片投递。普通视频只使用 `video.twimg.com` 的 HTTPS MP4 源，复用媒体下载队列与时长、大小限制。视频卡片使用共享深色海报风格，按作者、正文、视频预览、时间及统计排列，正文不充当标题。接口响应限制为 4 MiB，失败回退到 oEmbed 文字预览。

当前作者/评论头像已接入 B站、抖音、小红书、库街区和 Twitter/X（需开启 `FxTwitter`）：抖音优先 `avatar_thumb`，不可用时依次尝试 `avatar_medium`、`avatar_larger`；小红书保留平台返回的缩略处理参数和签名，不套用其他 CDN 的变换格式。快手、腾讯频道当前没有作者头像映射，网易云与 QQ 音乐展示歌手名和专辑封面，尚未提供歌手头像。海报、普通图文和评论共用 400 万像素的头像上限，超限或损坏素材回退文字占位；封面、作品原图和评论配图使用各自的图片预算。

配置入口仍集中在 `config/default_config.rs`：`show_comments` 默认开启，关闭后所有平台卡片及图集文字隐藏评论素材，作品评论数统计保留；B站关闭额外评论请求，小红书不再为有效电脑端内容额外抓移动评论页。`bili_quality`（默认720P）、`douyin_quality`、`xhs_quality`（默认1080P）分别选择360P/480P/720P/1080P；平台缺档时按实际源回退，原始源无尺寸时不猜档位。B站按需通过匿名 HTML5 补充缺少的720P，只采用完整、合法且更高清的单文件流，失败保留有效DASH。海报、文字及图集回复保留清晰度标注，不展示画质回退、匿名播放或源尺寸缺失的解释；`quality_notice` 仅供内部诊断和显式媒体探测。

小红书 `xiaohongshu/engagement.rs` 从笔记的 `interactInfo` 读取点赞、收藏、评论和分享统计，再通过移动端 HTTP 分享页补充 `commentData.comments`，不使用登录或外部浏览器。两份页面都必须匹配请求笔记 ID；移动端失败时保留电脑端结果，额外请求最多等待 6 秒。可见根评论按 `likeViewCount`（缺失时才用 `likeCount`）排序、去重、取三条，不查询受限分页接口。头像、`pictures[].url` 和 `emotes.json` 中的官方表情素材共用现有渲染资源预算，素材失效时保留文字。图集继续纯文字与原图投递。

匿名卡片实测（只在显式运行时访问平台，不读取本机凭据、不发送消息）：

```bash
NUONO_BILI_LIVE_URL=https://www.bilibili.com/video/BV1exp96eEun/ NUONO_BILI_LIVE_OUTPUT=/tmp/linkshownn-bili-preview cargo test --lib public_bilibili_live_preview -- --ignored --nocapture
NUONO_BILI_OPUS_LIVE_URL=https://www.bilibili.com/opus/1257833493956657155 NUONO_BILI_OPUS_LIVE_IMAGE_COUNT=3 NUONO_BILI_OPUS_LIVE_OUTPUT=/tmp/linkshownn-bili-opus-preview cargo test --lib public_bilibili_opus_live_preview -- --ignored --nocapture
NUONO_XHS_LIVE_OUTPUT=/tmp/linkshownn-xhs-preview cargo test --lib public_xiaohongshu_live_preview -- --ignored --nocapture
```

匿名媒体探测在独立测试进程运行，不读取数据库或登录凭据：

```bash
# 显式访问一个公开作品，输出是否取得经过验证的作品信息
cargo test --test http_smoke -- --media-probe https://www.douyin.com/video/7693165612066999571 http
# 显式验证实际下载，最多 32 MiB；样本保存在临时目录，不发送消息
cargo test --test http_smoke -- --media-probe https://v.douyin.com/B4nEt6lLK2w/ http-download
# B 站或小红书的匿名 HTTP 验证；不读取运行配置或保存账号 Cookie
cargo test --test http_smoke -- --media-probe https://www.bilibili.com/video/BV1jJhU6kETw http-download
# 库街区指定 720P，验证完整下载和实际尺寸
NUONO_MEDIA_PROBE_KUROBBS_QUALITY=720P cargo test --test http_smoke -- --media-probe https://www.kurobbs.com/mc/post/1562422064655937536 http-download
```

探测不会执行页面 JavaScript、发送聊天消息或保存平台 Cookie。可用 `NUONO_MEDIA_PROBE_PROXY` 显式设置代理。


## AcFun HLS 与直播海报

AcFun 只读取官方视频分享页已有的 `window.videoInfo` JSON，不执行脚本；链接稿件与分 P 必须匹配 `dougaId`、`videoList`、`currentVideoId` 和 `currentVideoInfo.id`。从该分 P 的 `ksPlayJson` 中按 `acfun_quality` 选真实 representation，保留主备 CDN 原始签名。使用正式头像或官方缩略图，`avatarImage` 的头像框 GIF 不作为 UP 主头像；香蕉数不伪装成 B站投币。

`DownloadCandidate.format` 明确区分直接媒体和 HLS。HLS 当前支持 `ENDLIST` 的未加密 MPEG-TS 点播，清单最多 256 KiB / 512 段；拒绝直播、AES/DRM、分离音轨、主清单、字节范围和 fMP4 初始化段等未支持的特性。每个分片和重定向复用媒体 URL、DNS 和私网保护；相对地址依据最终清单 URL 解析，保留其自己的签名参数。累计大小、配置时长和三个 CDN 源共用的 180 秒下载/封装期限同时生效，超限不会继续换源。用户选择不限大小/时长时仍保留清单和时限边界。

完整分片下载到请求独有临时目录后，生成只有固定本地文件名的清单。FFmpeg 只允许 `file` 协议，用 `-c copy` / `+faststart` 输出 MP4，不读取远程清单或任意 URL；封装后再次检查大小。下载失败、停用、取消或封装失败删除临时段和未发布文件；成功媒体沿用现有发送与清理生命周期。默认大小 49 MiB 不因接入 AcFun 而放宽，样本 720P 超限可选 540P 或显式调整限额。

B站直播使用 `CardPoster.live` 携带直播状态、人气、分区及房间号，和视频共用封面渐变、白字及主播头像布局，不使用播放量或视频清晰度字段。先读取房间数据，再尽力读取匹配 UID 的公开主播资料；主播接口失败仍保留有效房间信息。链接解析投递显式 `reply_current=false`，保留当前机器人路由、会话字符串 ID 与原生平台被动回复上下文；不改变命令前缀、自动监听和 `block`。

额外回归及匿名实测（不读取本机登录凭据，不发送真实聊天消息）：

```bash
cargo test --lib --locked hls_
cargo test --lib --locked hls_local_remux -- --ignored --nocapture
NUONO_ACFUN_LIVE_URL=https://www.acfun.cn/v/ac46873583 NUONO_ACFUN_LIVE_OUTPUT=/tmp/linkshownn-acfun-preview NUONO_ACFUN_LIVE_MAX_MB=128 cargo test --lib public_acfun_live_preview -- --ignored --nocapture
NUONO_BILI_ROOM_LIVE_URL=https://b23.tv/4WX4LKw NUONO_BILI_ROOM_LIVE_OUTPUT=/tmp/linkshownn-bili-room-preview cargo test --lib public_bilibili_room_live_preview -- --ignored --nocapture
```

AcFun 实测单独使用 128 MiB 测试预算验证完整 720P，不修改用户配置；可用 `NUONO_ACFUN_LIVE_QUALITY=540P` 与 `NUONO_ACFUN_LIVE_MAX_MB=49` 验证默认大小内的档位。独立 FFmpeg 合成测试验证实际 H.264/AAC 封装；普通回归验证清单特性、累计限额、主备预算、签名参数、私网/重定向拒绝、取消清理及无引用的原生路由。
