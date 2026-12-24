#!/usr/bin/env bash
# wocli-music installer
# https://github.com/yhan-sun/wocli-music

set -euo pipefail

REPO="yhan-sun/wocli-music"
DEFAULT_TAG="v0.4.19"
# Set WOCLI_DOWNLOAD_BASE=github to bypass the distribution gateway.
DOWNLOAD_BASE="${WOCLI_DOWNLOAD_BASE:-https://wocli.yhan.fun}"
DOWNLOAD_BASE="${DOWNLOAD_BASE%/}"
if [ "$DOWNLOAD_BASE" = "github" ]; then
    DOWNLOAD_BASE="https://github.com/${REPO}"
    LATEST_URL="https://api.github.com/repos/${REPO}/releases/latest"
else
    LATEST_URL="${DOWNLOAD_BASE}/api/releases/latest"
fi
TMPDIR_CLEANUP=""

cleanup() {
    if [ -n "${TMPDIR_CLEANUP:-}" ] && [ -d "$TMPDIR_CLEANUP" ]; then
        rm -rf "$TMPDIR_CLEANUP"
    fi
}
trap cleanup EXIT

# Colors for terminal output
RED='\033[0;31m'
GREEN='\033[0;32m'
BLUE='\033[0;34m'
YELLOW='\033[1;33m'
BOLD='\033[1m'
NC='\033[0m'

info() {
    printf "${BLUE}==>${NC} ${BOLD}%s${NC}\n" "$1"
}

success() {
    printf "${GREEN}==>${NC} ${BOLD}%s${NC}\n" "$1"
}

warn() {
    printf "${YELLOW}警告:${NC} %s\n" "$1"
}

error() {
    printf "${RED}错误:${NC} %s\n" "$1" >&2
    exit 1
}

usage() {
    cat <<EOF
wocli-music 官方安装脚本

用法:
  curl -fsSL https://wocli.yhan.fun/install.sh | bash
  或: ./install.sh [选项]

选项:
  -d, --dir <DIR>       指定可执行文件安装目录 (默认: ~/.local/bin 或 /usr/local/bin)
  -v, --version <VER>   指定安装版本 (默认: 最新正式发布版)
  -u, --uninstall       卸载 wocli-music
  -h, --help            显示帮助信息

环境变量:
  INSTALL_DIR           覆盖可执行文件安装目录
  VERSION               覆盖安装版本 (例如 v0.2.0)
  WOCLI_DOWNLOAD_BASE   分发地址 (默认 https://wocli.yhan.fun；github 表示直连)
EOF
}

detect_platform() {
    local os arch
    os="$(uname -s)"
    arch="$(uname -m)"

    case "$os" in
        Darwin)
            case "$arch" in
                arm64|aarch64) PLATFORM="macos-arm64" ;;
                x86_64|amd64)  PLATFORM="macos-x86_64" ;;
                *) error "不支持的 macOS 架构: $arch" ;;
            esac
            ;;
        Linux)
            case "$arch" in
                x86_64|amd64)  PLATFORM="linux-x86_64" ;;
                *) error "暂不支持此 Linux 架构: $arch (当前发行版仅提供 linux-x86_64)" ;;
            esac
            ;;
        *)
            error "不支持的操作系统: $os (wocli-music 当前支持 macOS 15+ 与 Linux x86_64)"
            ;;
    esac
}

get_downloader() {
    if command -v curl >/dev/null 2>&1; then
        DOWNLOADER="curl"
    elif command -v wget >/dev/null 2>&1; then
        DOWNLOADER="wget"
    else
        error "未找到 curl 或 wget，请先安装其中之一。"
    fi
}

download_file() {
    local url="$1"
    local dest="$2"
    if [ "$DOWNLOADER" = "curl" ]; then
        curl -fsSL "$url" -o "$dest"
    else
        wget -q "$url" -O "$dest"
    fi
}

fetch_latest_tag() {
    if [ -n "${VERSION:-}" ]; then
        TAG="$VERSION"
        return
    fi

    info "正在查询最新版本..."
    local latest=""
    if [ "$DOWNLOADER" = "curl" ]; then
        latest=$(curl --connect-timeout 10 --max-time 30 -fsSL "$LATEST_URL" 2>/dev/null | grep '"tag_name":' | sed -E 's/.*"([^"]+)".*/\1/' || true)
    else
        latest=$(wget --timeout=30 -qO- "$LATEST_URL" 2>/dev/null | grep '"tag_name":' | sed -E 's/.*"([^"]+)".*/\1/' || true)
    fi

    if [[ "$latest" =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
        TAG="$latest"
    else
        TAG="$DEFAULT_TAG"
        warn "获取最新版本信息失败，将默认安装 $TAG"
    fi
}

verify_sha256() {
    local file="$1"
    local expected="$2"
    local actual=""

    if command -v shasum >/dev/null 2>&1; then
        actual=$(shasum -a 256 "$file" | awk '{print $1}')
    elif command -v sha256sum >/dev/null 2>&1; then
        actual=$(sha256sum "$file" | awk '{print $1}')
    else
        error "系统未找到 shasum 或 sha256sum，无法校验安装包"
    fi

    if [ "$actual" != "$expected" ]; then
        error "SHA256 校验失败！\n期望值: $expected\n实际值: $actual"
    fi
}

# Only the selected installation is managed. Legacy wrappers may share a
# payload with another installation, so never infer ownership from their path.
select_install_dir() {
    local requested="${INSTALL_DIR%/}"
    [ ! -L "$requested" ] || error "安装目录不能是符号链接: $INSTALL_DIR"
    CREATED_DIR=0
    if [ ! -d "$INSTALL_DIR" ]; then
        if [ "$UNINSTALL" -eq 1 ]; then
            warn "未找到安装目录: $INSTALL_DIR"
            exit 0
        fi
        mkdir -p -- "$INSTALL_DIR"
        CREATED_DIR=1
    fi
    INSTALL_DIR=$(cd -P -- "$INSTALL_DIR" && pwd -P)
    [ "$INSTALL_DIR" != / ] || error "不能使用根目录作为安装目录"
    MANIFEST="$INSTALL_DIR/.wocli-install"
    PAYLOAD="$INSTALL_DIR/.wocli-music"
    for path in "$INSTALL_DIR/wocli" "$MANIFEST" "$PAYLOAD"; do
        [ ! -L "$path" ] || error "检测到符号链接，已停止: $path"
    done
    if [ -e "$MANIFEST" ]; then
        [ -f "$MANIFEST" ] || error "安装清单无效"
        local schema owner created
        {
            IFS= read -r schema && IFS= read -r owner && IFS= read -r created
        } < "$MANIFEST" || error "无法读取安装清单"
        [ "$schema" = "wocli-install-v1-$(uname -s)" ] && [ "$owner" = "$INSTALL_DIR" ] &&
            [[ "$created" =~ ^[01]$ ]] || error "安装清单与目录不匹配"
        CREATED_DIR=$created
        if [ -e "$PAYLOAD" ]; then
            [ -d "$PAYLOAD" ] && [ -z "$(find "$PAYLOAD" -type l -print -quit)" ] ||
                error "安装资源包含符号链接或目录无效"
        fi
    elif [ "$UNINSTALL" -eq 1 ]; then
        warn "未找到本目录的安装清单，已保留旧版或手工安装的文件: $INSTALL_DIR"
        exit 0
    elif [ -e "$PAYLOAD" ]; then
        error "未确认安装资源归属，已保留: $PAYLOAD"
    fi
}

uninstall() {
    info "正在卸载 wocli-music..."
    select_install_dir
    local target="$INSTALL_DIR/wocli" entry
    if [ -x "$target" ] && [ -f "$target" ]; then
        "$target" daemon stop || error "无法停止后台，已取消卸载"
    fi
    rm -f -- "$target"
    # The manifest lists files and directories in child-before-parent order.
    # Do not remove unlisted data, even if it lives beside the bundled library.
    while IFS= read -r entry; do
        case "$entry" in
            .wocli-music/*)
                case "/$entry/" in */../*|*/./*) error "安装清单含无效路径" ;; esac
                if [ -d "$INSTALL_DIR/$entry" ]; then
                    rmdir -- "$INSTALL_DIR/$entry" 2>/dev/null || true
                else
                    rm -f -- "$INSTALL_DIR/$entry"
                fi ;;
        esac
    done < "$MANIFEST"
    rmdir -- "$PAYLOAD" 2>/dev/null || true
    rm -f -- "$MANIFEST"
    if [ "$CREATED_DIR" -eq 1 ]; then
        rmdir -- "$INSTALL_DIR" 2>/dev/null || true
    fi
    success "已卸载: ${target}，保留曲库与设置。"
    exit 0
}

main() {
    INSTALL_DIR="${INSTALL_DIR:-}"
    VERSION="${VERSION:-}"
    UNINSTALL=0

    while [ $# -gt 0 ]; do
        case "$1" in
            -d|--dir)
                INSTALL_DIR="$2"
                shift 2
                ;;
            -v|--version)
                VERSION="$2"
                shift 2
                ;;
            -u|--uninstall)
                UNINSTALL=1
                shift
                ;;
            -h|--help)
                usage
                exit 0
                ;;
            *)
                error "未知选项: $1 (使用 --help 查看选项)"
                ;;
        esac
    done

    if [ -z "$INSTALL_DIR" ]; then
        if [ "$(id -u)" -eq 0 ]; then
            INSTALL_DIR="/usr/local/bin"
        else
            INSTALL_DIR="$HOME/.local/bin"
        fi
    fi

    if [ $UNINSTALL -eq 1 ]; then
        uninstall
    fi

    detect_platform
    get_downloader
    fetch_latest_tag

    local version_clean="${TAG#v}"
    local filename="wocli-music-${version_clean}-${PLATFORM}.tar.gz"
    [[ "$TAG" =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]] || error "版本号无效: $TAG (例如 v0.3.4)"
    local download_url="${DOWNLOAD_BASE}/releases/download/${TAG}/${filename}"
    local sums_url="${DOWNLOAD_BASE}/releases/download/${TAG}/SHA256SUMS"

    TMPDIR_CLEANUP="$(mktemp -d 2>/dev/null || mktemp -d -t 'wocli-install')"
    local tmpdir="$TMPDIR_CLEANUP"

    info "平台: ${PLATFORM}"
    info "目标版本: ${TAG}"
    info "下载地址: ${download_url}"

    download_file "$download_url" "$tmpdir/$filename"
    download_file "$sums_url" "$tmpdir/SHA256SUMS"

    local expected_hash
    expected_hash=$(awk -v name="$filename" '$2 == name && length($1) == 64 && $1 !~ /[^0-9a-fA-F]/ { print tolower($1) }' "$tmpdir/SHA256SUMS")
    [[ "$expected_hash" =~ ^[0-9a-f]{64}$ ]] || error "SHA256SUMS 中缺少唯一有效的安装包校验值"
    info "正在校验 SHA256..."
    verify_sha256 "$tmpdir/$filename" "$expected_hash"
    success "SHA256 校验通过: $expected_hash"

    info "正在解压安装包..."
    tar -xzf "$tmpdir/$filename" -C "$tmpdir"
    local extract_dir="$tmpdir/wocli-music-${version_clean}-${PLATFORM}"

    local candidate_version
    candidate_version=$("$extract_dir/wocli" --version) || error "新版本无法启动，已保留原安装"
    [ "$candidate_version" = "wocli-music $version_clean" ] || error "安装包版本不符，已保留原安装"
    select_install_dir
    if [ -x "$INSTALL_DIR/wocli" ]; then
        info "正在停止旧版本的托盘和后台服务..."
        "$INSTALL_DIR/wocli" tray stop || true
        "$INSTALL_DIR/wocli" daemon stop
    fi

    if [ "$(uname -s)" = "Darwin" ]; then
        cp -f "$extract_dir/wocli" "$INSTALL_DIR/wocli"
        chmod +x "$INSTALL_DIR/wocli"
        xattr -d com.apple.quarantine "$INSTALL_DIR/wocli" 2>/dev/null || true
        codesign -s - --force "$INSTALL_DIR/wocli" 2>/dev/null || true
    else
        # Keep the Linux runtime and its $ORIGIN/lib in a private directory
        # per launcher, so custom installs cannot remove each other's files.
        mkdir -p -- "$PAYLOAD"
        cp -R "$extract_dir/." "$PAYLOAD/"
        chmod +x "$PAYLOAD/wocli"
        cat > "$INSTALL_DIR/wocli" <<'WRAPPER'
#!/bin/sh
exec "$(dirname -- "$0")/.wocli-music/wocli" "$@"
WRAPPER
        chmod +x "$INSTALL_DIR/wocli"
    fi

    {
        printf 'wocli-install-v1-%s\n%s\n%s\n' "$(uname -s)" "$INSTALL_DIR" "$CREATED_DIR"
        if [ -d "$PAYLOAD" ]; then
            (cd "$extract_dir" && find . -depth -mindepth 1 -print | sed 's|^\./|.wocli-music/|')
        fi
    } > "$MANIFEST"

    local ver
    ver=$("$INSTALL_DIR/wocli" --version) || error "安装后启动失败"
    [ "$ver" = "$candidate_version" ] || error "安装后版本校验失败"
    success "wocli-music ${TAG} 已成功安装至: $INSTALL_DIR/wocli"

    # Check PATH
    case ":$PATH:" in
        *":$INSTALL_DIR:"*) ;;
        *)
            printf "\n"
            warn "$INSTALL_DIR 不在你的 PATH 环境变量中。"
            printf "请将以下内容添加到你的终端配置文件 (~/.bashrc, ~/.zshrc 等):\n\n"
            printf "  ${BOLD}export PATH=\"%s:\$PATH\"${NC}\n\n" "$INSTALL_DIR"
            printf "然后执行: ${BOLD}source ~/.zshrc${NC} (或重开终端)\n"
            ;;
    esac

    printf "\n"
    success "🎉 安装完成！快速开始："
    printf "  • 启动终端界面: ${BOLD}wocli${NC}\n"
    printf "  • 搜索并播放:   ${BOLD}wocli play '周杰伦'${NC}\n"
    printf "  • 查看帮助:     ${BOLD}wocli --help${NC}\n"
}

main "$@"
