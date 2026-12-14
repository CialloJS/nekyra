# Nekyra

Rust 实现的 OneBot 11 端。不重写协议、不开 mock，直接拉起你本机的 QQNT 客户端，在客户端原生调用之上暴露 OneBot 接口——消息收发、群管理

> 支持 Windows 与 Linux；实测客户端版本 `9.9.38-55398`（其他版本的内部偏移可能对不上）。仅 Windows 提供进程内钩子（合并转发自定义节点等改写），Linux 上相关功能自动降级。

## 功能

- **消息**：私聊/群聊的文字、图片、表情、@、回复、戳一戳、表情回应；收发均上报
- **合并转发**：自定义节点合并转发（`send_group_forward_msg`），卡片在 PC/手机两端正常渲染展开
- **历史**：群与私聊的历史消息翻页、单条消息获取、合并转发内容展开
- **群管理**：禁言、踢人、群名片、群名、退群、加群/加好友审批
- **端点**：HTTP API、正向 WebSocket（`/ws`）、反向 WebSocket，三种可同时开
- **网页控制台**：扫码登录、账号管理、实时消息、调试台、日志查看（可改 `0.0.0.0` 供局域网访问）

## 获取

- **直接下载**：[Releases](../../releases) 提供 Windows x64（zip）与 Linux x86_64 / aarch64 / armv7（tar.gz，主程序 musl 静态链接；桥模块为动态链接，要求 glibc 2.31+）的成品包
- **自行构建**：见下文

## 构建

前端产物在编译期嵌进二进制（rust-embed），所以先构建前端再编译 Rust：

```bash
cd webui
npm install
npm run build
cd ..
cargo build --release
```

产物：`target/release/nekyra.exe` 与 `target/release/nekyra_proton.dll`（放一起即可，运行时会自动部署进客户端目录）。

## 运行

```bash
./nekyra.exe            # 配置路径可选，默认读同目录的 config.toml
```

首次运行若没有 `config.toml`，会按内置模板自动生成一份（带完整注释，`qqnt.exe` 留空则自动探测安装位置），不需要手动复制示例文件。

首次启动会自动接管客户端并弹出扫码页；配置过自动登录的账号直接登录。默认端口：

| 端口 | 用途 |
|---|---|
| `5700` | OneBot HTTP API（`/ws` 同时是正向 WebSocket） |
| `5701` | 网页控制台 |

## Docker

镜像内置 QQNT Linux 客户端与虚拟屏，开箱即用（`docker compose up -d`，或从 GHCR 拉 `ghcr.io/<owner>/nekyra`）：

- 首次启动会在卷里生成 `/data/config.toml`：监听 `0.0.0.0`、客户端路径 `/opt/QQ/qq`、启动参数带 `--no-sandbox --disable-dev-shm-usage --disable-gpu`
- 浏览器打开 `http://localhost:5701` 扫码登录；配置与客户端 profile 都在 `/data` 卷里，重建容器不丢登录
- 官方 QQ deb 地址随版本变，换版本时 `docker build --build-arg QQ_DEB_URL=... .`
- 容器内监听的是 `0.0.0.0`，`onebot.http.token` / `webui.token` 务必设上

## 配置速览

全部配置项都在首次运行自动生成的 `config.toml` 里，带完整注释；常用的几项：

- `onebot.http.token` / `onebot.ws.token`：OneBot 鉴权 token
- `onebot.reverse_ws`：反向 WS 上报目标（可配多组）
- `onebot.post_format`：`array`（消息段数组）或 `string`（CQ 码），`raw_message` 始终是 CQ 码
- `qqnt.silent`：是否把客户端窗口藏进独立桌面
- `webui.token`：控制台访问口令，对外监听时务必设置

## OneBot 接口

支持的 action（完整列表见 `crates/onebot/src/action.rs`）：

- 消息：`send_private_msg`、`send_group_msg`、`send_msg`、`send_group_forward_msg`、`send_private_forward_msg`、`get_msg`、`get_forward_msg`、`get_group_msg_history`、`get_friend_msg_history`、`delete_msg`
- 资料与列表：`get_login_info`、`get_friend_list`、`get_group_list`、`get_stranger_info`、`get_group_info`、`get_group_member_list`、`get_group_member_info`
- 群管理：`set_group_ban`、`set_group_whole_ban`、`set_group_kick`、`set_group_card`、`set_group_name`、`set_group_leave`
- 互动：`set_msg_emoji_like`、`send_like`、`send_poke`
- 请求处理：`set_friend_add_request`、`set_group_add_request`
- 其他：`get_status`、`get_version_info`、`can_send_image`、`can_send_record`、`raw`（按路径直调客户端内部接口）

## 工程结构

```
├── src/               nekyra 主程序：启动 → 接管 → 登录 → 收事件
└── crates/
    ├── core/          能力契约：消息、事件、账号等跨层类型（QqntApi trait）
    ├── config/        配置加载与校验
    ├── onebot/        OneBot 11 协议：action 分发、事件转换、上报格式
    ├── server/        OneBot 端点（HTTP / 正向 WS / 反向 WS）
    ├── qqnt/          客户端驱动：把能力契约翻译成客户端的原生调用
    ├── proton/        注入客户端的私有模块：桥、钩子（nekyra_proton.dll，仅 Windows）
    └── webui/         网页控制台（Vite + TypeScript，构建产物嵌进二进制）
```

## 已知限制

- 合并转发的自定义节点身份（号码/昵称）在 QQ 客户端内会显示为本账号——服务端把上传体里的节点发送者完全归属给上传者本人，客户端内伪造他人身份不可行；`get_forward_msg` 返回的仍是当初写入的自定义身份
- 客户端版本升级可能改变内部接口偏移，需要同步更新 `crates/qqnt/src/driver.rs` 与 `crates/proton/src/hook.rs` 中的地址

## 许可证

[AGPL-3.0-only](https://www.gnu.org/licenses/agpl-3.0.html)
