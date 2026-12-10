#!/usr/bin/env bash
set -euo pipefail

REPO_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

PORT=7733
FLEX_HOST=""
DAX_CHANNEL=1
PROFILE="hybrid"
USE_MIRROR=0
SKIP_BUILD=0
NO_SERVICE=0
REMOTE_TARGET=""
FORWARD_ARGS=()

log() {
    printf '[deploy] %s\n' "$*"
}

warn() {
    printf '[deploy][WARN] %s\n' "$*" >&2
}

die() {
    printf '[deploy][ERROR] %s\n' "$*" >&2
    exit 1
}

usage() {
    cat <<'EOF'
ft8.rs FlexRadio + Web UI 自动部署脚本

用法:
  bash deploy.sh [选项]

选项:
  --port <PORT>          Web UI 监听端口 (默认: 7733)
  --host <FLEX_IP>       FlexRadio IP 地址 (留空则自动发现，仅首次生成 config.json 时写入)
  --dax <1..8>           默认 DAX RX 通道 (默认: 1，仅首次生成 config.json 时写入)
  --profile <NAME>       解码模式: wsjtx | wsjtx-plus | jtdx | hybrid | dx (默认: hybrid)
  --mirror               使用国内镜像 (rsproxy.cn) 加速 rustup 与 crates.io 下载
  --skip-build           跳过 cargo build --release (已有编译产物时用于快速更新 Web UI/服务)
  --no-service           不安装/不启动 systemd 服务
  --remote <user@host>   将本机 ft8rs 打包推送到目标服务器并远程自动部署
  -h, --help             显示此帮助信息

示例:
  # 本机一键部署（默认 7733 端口 + 开机自启）
  bash deploy.sh

  # 本机使用国内镜像部署并指定端口与电台 IP
  bash deploy.sh --mirror --port 7733 --host 10.20.21.11

  # 从本机直接推送并自动部署到一台全新 Ubuntu 服务器
  bash deploy.sh --remote wyb@10.0.3.108 --mirror
EOF
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --port)
            [[ $# -ge 2 ]] || die "--port 需要参数"
            PORT="$2"
            FORWARD_ARGS+=("$1" "$2")
            shift 2
            ;;
        --host)
            [[ $# -ge 2 ]] || die "--host 需要参数"
            FLEX_HOST="$2"
            FORWARD_ARGS+=("$1" "$2")
            shift 2
            ;;
        --dax)
            [[ $# -ge 2 ]] || die "--dax 需要参数"
            DAX_CHANNEL="$2"
            FORWARD_ARGS+=("$1" "$2")
            shift 2
            ;;
        --profile)
            [[ $# -ge 2 ]] || die "--profile 需要参数"
            PROFILE="$2"
            FORWARD_ARGS+=("$1" "$2")
            shift 2
            ;;
        --mirror)
            USE_MIRROR=1
            FORWARD_ARGS+=("$1")
            shift
            ;;
        --skip-build)
            SKIP_BUILD=1
            FORWARD_ARGS+=("$1")
            shift
            ;;
        --no-service)
            NO_SERVICE=1
            FORWARD_ARGS+=("$1")
            shift
            ;;
        --remote)
            [[ $# -ge 2 ]] || die "--remote 需要参数 (例如 wyb@10.0.3.108)"
            REMOTE_TARGET="$2"
            shift 2
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            die "未知参数: $1 (运行 --help 查看用法)"
            ;;
    esac
done

# Validate numeric and enum arguments
[[ "$PORT" =~ ^[0-9]+$ ]] && (( PORT >= 1 && PORT <= 65535 )) || die "无效端口: $PORT"
[[ "$DAX_CHANNEL" =~ ^[1-8]$ ]] || die "无效 DAX 通道: $DAX_CHANNEL (应为 1..8)"
case "$PROFILE" in
    wsjtx|wsjtx-plus|jtdx|hybrid|dx) ;;
    *) die "无效解码模式: $PROFILE" ;;
esac

# Remote push mode
if [[ -n "$REMOTE_TARGET" ]]; then
    command -v ssh >/dev/null 2>&1 || die "缺少 ssh 命令"
    command -v tar >/dev/null 2>&1 || die "缺少 tar 命令"

    log "正在将 $REPO_DIR 打包推送到 $REMOTE_TARGET:~/ft8rs ..."
    tar -czf - \
        --exclude='target' \
        --exclude='web/config.json' \
        --exclude='web/__pycache__' \
        -C "$REPO_DIR" . \
        | ssh -o StrictHostKeyChecking=accept-new "$REMOTE_TARGET" \
            "mkdir -p ~/ft8rs && tar -xzf - -C ~/ft8rs && chmod +x ~/ft8rs/deploy.sh"

    REMOTE_CMD="bash ~/ft8rs/deploy.sh"
    if [[ ${#FORWARD_ARGS[@]} -gt 0 ]]; then
        REMOTE_CMD+=" $(printf '%q ' "${FORWARD_ARGS[@]}")"
    fi
    log "在 $REMOTE_TARGET 上执行远程部署..."
    exec ssh -t -o StrictHostKeyChecking=accept-new "$REMOTE_TARGET" "$REMOTE_CMD"
fi

run_sudo() {
    if [[ "$(id -u)" -eq 0 ]]; then
        "$@"
    else
        sudo "$@"
    fi
}

install_system_deps() {
    local required=(build-essential pkg-config libasound2-dev python3 curl ca-certificates)
    local missing=()
    local pkg
    for pkg in "${required[@]}"; do
        if ! dpkg -s "$pkg" >/dev/null 2>&1; then
            missing+=("$pkg")
        fi
    done

    if [[ ${#missing[@]} -eq 0 ]]; then
        log "系统依赖已完整安装，跳过 apt-get。"
        return
    fi

    command -v apt-get >/dev/null 2>&1 || die "未找到 apt-get，请手动安装依赖: ${missing[*]}"
    log "正在安装缺失的系统依赖: ${missing[*]}"
    run_sudo apt-get update -qq
    run_sudo apt-get install -y "${missing[@]}"
}

ensure_rust_toolchain() {
    if [[ -f "$HOME/.cargo/env" ]]; then
        # shellcheck disable=SC1091
        . "$HOME/.cargo/env"
    fi

    local need_install=0
    if command -v rustc >/dev/null 2>&1 && command -v cargo >/dev/null 2>&1; then
        local ver minor
        ver="$(rustc --version | awk '{print $2}')"
        minor="$(printf '%s' "$ver" | cut -d. -f2)"
        if [[ "$minor" =~ ^[0-9]+$ ]] && (( minor >= 85 )); then
            log "检测到可用 Rust 工具链: $(rustc --version)"
            return
        fi
        warn "当前 rustc ($ver) 版本过低（apt 旧版无法编译 ft8rs），将使用 rustup 安装最新稳定版。"
        need_install=1
    else
        need_install=1
    fi

    if (( need_install )); then
        log "正在通过 rustup 安装最新稳定版 Rust..."
        if (( USE_MIRROR )); then
            export RUSTUP_DIST_SERVER="https://rsproxy.cn"
            export RUSTUP_UPDATE_ROOT="https://rsproxy.cn/rustup"
            curl --proto '=https' --tlsv1.2 -sSf https://rsproxy.cn/rustup-init.sh \
                | sh -s -- -y --default-toolchain stable
        else
            if ! curl --proto '=https' --tlsv1.2 -sSf --connect-timeout 15 https://sh.rustup.rs \
                | sh -s -- -y --default-toolchain stable; then
                warn "官方 rustup 源连接失败，自动切换 rsproxy.cn 镜像安装..."
                export RUSTUP_DIST_SERVER="https://rsproxy.cn"
                export RUSTUP_UPDATE_ROOT="https://rsproxy.cn/rustup"
                curl --proto '=https' --tlsv1.2 -sSf https://rsproxy.cn/rustup-init.sh \
                    | sh -s -- -y --default-toolchain stable
            fi
        fi
        # shellcheck disable=SC1091
        . "$HOME/.cargo/env"
        log "Rust 安装完成: $(rustc --version)"
    fi
}

build_release_cli() {
    local bin_path="$REPO_DIR/target/release/ft8rs-cli"
    if (( SKIP_BUILD )); then
        [[ -x "$bin_path" ]] || die "已指定 --skip-build 但未找到二进制: $bin_path"
        log "跳过编译，复用现有二进制: $bin_path"
        return
    fi

    if [[ "$(uname -m)" == "x86_64" ]]; then
        if ! grep -q 'avx2' /proc/cpuinfo || ! grep -q 'fma' /proc/cpuinfo || ! grep -q 'bmi2' /proc/cpuinfo; then
            warn "CPU 不支持完整 x86-64-v3 指令集，自动改用 RUSTFLAGS='-C target-cpu=native'"
            export RUSTFLAGS="-C target-cpu=native"
        fi
    fi

    if (( USE_MIRROR )); then
        export CARGO_REGISTRIES_CRATES_IO_PROTOCOL="sparse"
        export CARGO_SOURCE_CRATES_IO_REPLACE_WITH="rsproxy-sparse"
        export CARGO_SOURCE_RSPROXY_SPARSE_REGISTRY="sparse+https://rsproxy.cn/index/"
    fi

    log "正在编译 Release 版 ft8rs-cli（首次编译约需 1~3 分钟）..."
    (cd "$REPO_DIR" && cargo build --release -p ft8rs-cli)
    [[ -x "$bin_path" ]] || die "编译完成后未找到 $bin_path"
    log "编译成功: $bin_path"
}

prepare_web_assets() {
    local web_dir="$REPO_DIR/web"
    local cty_dest="$web_dir/cty.dat"
    local cfg_path="$web_dir/config.json"

    chmod +x "$web_dir/server.py" "$web_dir/pskreporter.py" "$web_dir/dxcc.py"

    if [[ ! -f "$cty_dest" ]]; then
        local src=""
        for cand in /usr/share/hamradio-files/cty.dat /usr/share/wsjtx/cty.dat /usr/share/jtdx/cty.dat; do
            if [[ -f "$cand" ]]; then
                src="$cand"
                break
            fi
        done
        if [[ -n "$src" ]]; then
            cp "$src" "$cty_dest"
            log "已复制系统 DXCC 国家库: $src -> $cty_dest"
        else
            log "尝试下载 cty.dat DXCC 国家库..."
            if ! curl -fsSL --connect-timeout 10 https://www.country-files.com/cty/cty.dat -o "$cty_dest"; then
                rm -f "$cty_dest"
                warn "无法下载 cty.dat，国家解析将仅在安装 hamradio-files 后生效。"
            fi
        fi
    fi

    if [[ -f "$cfg_path" ]]; then
        log "检测到已有配置 $cfg_path，保持原配置不变。"
    else
        log "生成默认配置 $cfg_path (host='${FLEX_HOST:-自动发现}', dax=${DAX_CHANNEL}, profile=${PROFILE})"
        python3 - "$cfg_path" "$FLEX_HOST" "$DAX_CHANNEL" "$PROFILE" <<'PY'
import json, sys
from pathlib import Path

cfg_path, host, dax_s, profile = sys.argv[1:5]
cfg = {
    "auto_start": True,
    "mode": "multiflex",
    "host": host,
    "port": 4992,
    "dax_channel": int(dax_s),
    "station": "",
    "freq_mhz": "",
    "ant": "ANT1",
    "channel": "mono",
    "udp_bind": "0.0.0.0:0",
    "profile": profile,
    "my_call": "",
    "my_grid": "",
    "his_call": "",
    "his_grid": "",
    "low": "",
    "high": "",
    "rx_frequency": "",
    "swl": False,
    "nagain": False,
    "jtdx_threads": "",
    "hybrid_experiment": False,
    "udp": False,
    "udp_host": "127.0.0.1",
    "udp_port": 2238,
    "pskr_enabled": False,
    "pskr_callsign": "",
    "pskr_locator": "",
    "pskr_antenna": "",
    "pskr_host": "report.pskreporter.info",
    "pskr_port": 4739,
    "pskr_interval_sec": 300,
    "pskr_fallback_freq_mhz": "",
}
Path(cfg_path).write_text(json.dumps(cfg, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
PY
    fi
}

install_service() {
    if (( NO_SERVICE )); then
        log "已指定 --no-service，跳过 systemd 服务安装。"
        return
    fi

    local py_bin
    py_bin="$(command -v python3)"
    local unit_content
    unit_content="[Unit]
Description=ft8.rs FlexRadio Web UI (port ${PORT})
After=network-online.target

[Service]
Type=simple
WorkingDirectory=${REPO_DIR}
ExecStart=${py_bin} ${REPO_DIR}/web/server.py --host 0.0.0.0 --port ${PORT}
Restart=always
RestartSec=3

[Install]
WantedBy=default.target
"

    local user_state=""
    user_state="$(systemctl --user is-system-running 2>/dev/null || true)"

    if [[ "$(id -u)" -ne 0 ]] && [[ "$user_state" == "running" || "$user_state" == "degraded" ]]; then
        local linger_val
        linger_val="$(loginctl show-user "$USER" -p Linger --value 2>/dev/null || echo "no")"
        if [[ "$linger_val" != "yes" ]]; then
            log "开启用户 Linger 以确保退出 SSH 后服务继续运行..."
            loginctl enable-linger "$USER" 2>/dev/null || run_sudo loginctl enable-linger "$USER"
        fi

        local unit_dir="$HOME/.config/systemd/user"
        mkdir -p "$unit_dir"
        printf '%s' "$unit_content" > "$unit_dir/ft8rs-web.service"
        systemctl --user daemon-reload
        systemctl --user enable ft8rs-web.service
        systemctl --user restart ft8rs-web.service
        SERVICE_SCOPE="user"
        log "已启动 systemd --user 服务: ft8rs-web.service"
    elif [[ -d /run/systemd/system ]]; then
        local sys_unit="${unit_content/WantedBy=default.target/WantedBy=multi-user.target}"
        sys_unit="${sys_unit/\[Service\]/[Service]
User=${USER}}"
        printf '%s' "$sys_unit" | run_sudo tee /etc/systemd/system/ft8rs-web.service >/dev/null
        run_sudo systemctl daemon-reload
        run_sudo systemctl enable ft8rs-web.service
        run_sudo systemctl restart ft8rs-web.service
        SERVICE_SCOPE="system"
        log "已启动系统级 systemd 服务: ft8rs-web.service"
    else
        SERVICE_SCOPE="none"
        warn "未检测到 systemd 运行环境，请手动启动 Web 服务:"
        warn "  nohup ${py_bin} ${REPO_DIR}/web/server.py --host 0.0.0.0 --port ${PORT} >/tmp/ft8rs-web.log 2>&1 &"
    fi
}

verify_deployment() {
    if (( NO_SERVICE )) || [[ "${SERVICE_SCOPE:-none}" == "none" ]]; then
        return
    fi

    local ok=0
    local i
    for i in $(seq 1 10); do
        if curl -sf "http://127.0.0.1:${PORT}/api/status" >/dev/null 2>&1; then
            ok=1
            break
        fi
        sleep 1
    done

    if (( ok == 0 )); then
        warn "服务启动后 10 秒内未能访问 http://127.0.0.1:${PORT}/api/status，请检查日志。"
        return 1
    fi

    local lan_ip
    lan_ip="$(hostname -I 2>/dev/null | awk '{print $1}')"
    lan_ip="${lan_ip:-127.0.0.1}"

    printf '\n============================================================\n'
    printf 'ft8.rs 部署完成！\n'
    printf '  Web 控制台 : http://%s:%s\n' "$lan_ip" "$PORT"
    printf '  CLI 二进制 : %s/target/release/ft8rs-cli\n' "$REPO_DIR"
    printf '  配置文件   : %s/web/config.json\n' "$REPO_DIR"
    if [[ "$SERVICE_SCOPE" == "user" ]]; then
        printf '  服务管理   : systemctl --user status|restart|stop ft8rs-web.service\n'
    else
        printf '  服务管理   : sudo systemctl status|restart|stop ft8rs-web.service\n'
    fi
    printf '============================================================\n'
}

SERVICE_SCOPE="none"
install_system_deps
ensure_rust_toolchain
build_release_cli
prepare_web_assets
install_service
verify_deployment
