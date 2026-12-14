# Nekyra 容器镜像：内置 QQNT Linux 客户端与虚拟屏，开箱跑 OneBot 11。
#
#   docker build -t nekyra .
#   docker run -d --name nekyra -p 5700:5700 -p 5701:5701 -v nekyra-data:/data nekyra
#
# 首次启动会生成 /data/config.toml（监听 0.0.0.0），浏览器打开 http://localhost:5701 扫码登录。

# 一、前端：产物在编译期嵌进二进制（rust-embed）
FROM node:22-bookworm-slim AS webui
WORKDIR /src/webui
COPY webui/package.json webui/package-lock.json ./
RUN npm ci
COPY webui/ ./
RUN npm run build

# 二、Rust：主程序 + 桥模块（cdylib，.so 由 QQNT 动态加载）
FROM rust:1-bookworm AS build
WORKDIR /src
# 不带 rust-toolchain.toml：直接镜像里的 stable，免得 rustup 再下载一份工具链
COPY Cargo.toml Cargo.lock ./
COPY src ./src
COPY crates ./crates
COPY --from=webui /src/webui/dist ./webui/dist
RUN cargo build --release --locked --workspace

# 三、运行镜像：Debian + QQNT Linux
FROM debian:bookworm-slim

# 官方 deb 直链（3.2.36 对应客户端 NT 9.9.38，与本项目实测版本一致）。
# 该 CDN 只对国内网络开放，CI（海外）下不动；QQ_DEB_MIRROR 是 GitHub 上的存档镜像兜底。
# 换别的版本时 --build-arg QQ_DEB_URL=... 覆盖即可。
ARG QQ_DEB_URL=https://qqdl.gtimg.cn/qqfile/QQNTV2/9.9.38/release/94678ac2/QQ_3.2.36_261202_amd64_01.deb
ARG QQ_DEB_MIRROR=https://github.com/Rodert/qq-versions/releases/download/qq-packages-20260813-1d08f1d4/QQ_3.2.32_260812_amd64_01.deb

ENV DEBIAN_FRONTEND=noninteractive

# xvfb：无头虚拟屏（QQNT 是 Electron）；字体：客户端界面中文不乱码
# Electron 的常见运行库也一并装上，QQ 的 deb 依赖不一定写全
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
      ca-certificates curl xvfb dbus-x11 fonts-wqy-microhei \
      libgbm1 libasound2 libnss3 libxss1 libxtst6 libgtk-3-0 libnotify4 libsecret-1-0 \
      libxshmfence1 libcups2 libdrm2 libxcomposite1 libxdamage1 libxrandr2 libxkbcommon0 \
      libpango-1.0-0 libcairo2 \
    && curl -fsSL -o /tmp/qq.deb "$QQ_DEB_URL" || curl -fsSL -o /tmp/qq.deb "$QQ_DEB_MIRROR" \
    && apt-get install -y --no-install-recommends /tmp/qq.deb \
    && rm -f /tmp/qq.deb \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /app
COPY --from=build /src/target/release/nekyra /app/nekyra
COPY --from=build /src/target/release/libnekyra_proton.so /app/libnekyra_proton.so
COPY docker/entrypoint.sh /usr/local/bin/entrypoint.sh
RUN chmod +x /usr/local/bin/entrypoint.sh

# 配置、客户端 profile 都落在 /data，挂成卷就能持久化
ENV HOME=/data \
    XDG_CONFIG_HOME=/data/.config \
    XDG_RUNTIME_DIR=/tmp/runtime

VOLUME ["/data"]
EXPOSE 5700 5701

ENTRYPOINT ["/usr/local/bin/entrypoint.sh"]
