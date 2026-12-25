#!/bin/bash
# 构建 release 版 Kototerm.app。
#   scripts/bundle.sh             生成 target/bundle/Kototerm.app
#   scripts/bundle.sh --install   另外安装到 /Applications，并把 kotoctl 链接到 ~/.local/bin
#
# 签名：优先用本机的 Apple Development 证书，这样重新安装后系统仍认得它，文件夹访问等
# 授权不必重新给；没有证书时用临时签名。可用 KOTOTERM_SIGN_IDENTITY 指定（- 表示临时签名）。
set -euo pipefail
cd "$(dirname "$0")/.."

install=0
case "${1:-}" in
    "") ;;
    --install) install=1 ;;
    *) echo "用法：scripts/bundle.sh [--install]" >&2; exit 2 ;;
esac

target_dir=${CARGO_TARGET_DIR:-target}
app=$target_dir/bundle/Kototerm.app
installed=/Applications/Kototerm.app
minimum_system=13.0
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
build=$(git rev-list --count HEAD 2>/dev/null || echo 1)

if [[ $install == 1 ]] && pgrep -qf "^$installed/Contents/MacOS/kototerm"; then
    echo "Kototerm 正在运行。先退出它（里面的会话会结束），再重新安装。" >&2
    exit 1
fi

MACOSX_DEPLOYMENT_TARGET=$minimum_system cargo build --release --locked --bins

rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$target_dir/release/kototerm" "$target_dir/release/kotoctl" "$app/Contents/MacOS/"
cp licenses/* "$app/Contents/Resources/"

# 图标源文件是 Icon Composer 格式：Assets.car 供新系统使用，.icns 供旧系统使用。
resources=$(cd "$app/Contents/Resources" && pwd)
if ! log=$(xcrun actool "$PWD/assets/Kototerm.icon" --compile "$resources" \
    --app-icon Kototerm --output-partial-info-plist "$resources/icon.plist" \
    --platform macosx --minimum-deployment-target "$minimum_system" --errors 2>&1) \
    || [[ ! -f $resources/Assets.car || ! -f $resources/Kototerm.icns ]]; then
    echo "图标编译失败：" >&2
    echo "$log" >&2
    exit 1
fi
rm "$resources/icon.plist"

cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleDevelopmentRegion</key><string>zh-Hans</string>
    <key>CFBundleExecutable</key><string>kototerm</string>
    <key>CFBundleIconFile</key><string>Kototerm</string>
    <key>CFBundleIconName</key><string>Kototerm</string>
    <key>CFBundleIdentifier</key><string>dev.minerei.kototerm</string>
    <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
    <key>CFBundleName</key><string>Kototerm</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>$version</string>
    <key>CFBundleVersion</key><string>$build</string>
    <key>LSApplicationCategoryType</key><string>public.app-category.developer-tools</string>
    <key>LSMinimumSystemVersion</key><string>$minimum_system</string>
    <key>NSHighResolutionCapable</key><true/>
    <key>NSAppleEventsUsageDescription</key><string>终端里运行的程序想要控制其他应用。</string>
    <key>NSLocalNetworkUsageDescription</key><string>终端里运行的程序想要访问本地网络上的设备。</string>
</dict>
</plist>
PLIST
plutil -lint -s "$app/Contents/Info.plist"

identity=${KOTOTERM_SIGN_IDENTITY:-$(security find-identity -v -p codesigning \
    | sed -n 's/^ *[0-9]*) \([0-9A-F]*\) "Apple Development.*/\1/p' | head -1)}
identity=${identity:--}
codesign --force --sign "$identity" --identifier dev.minerei.kototerm.kotoctl "$app/Contents/MacOS/kotoctl"
codesign --force --sign "$identity" "$app"
codesign --verify --strict --deep "$app"
echo "已生成 $app（$version，构建 $build）"

[[ $install == 1 ]] || exit 0

rm -rf "$installed"
ditto "$app" "$installed"
echo "已安装 $installed"

# 只创建或更新指向应用的链接，不覆盖用户自己放在那里的文件。
link=$HOME/.local/bin/kotoctl
if [[ -e $link && ! -L $link ]]; then
    echo "$link 已存在且不是链接，没有改动。可直接使用 $installed/Contents/MacOS/kotoctl" >&2
else
    mkdir -p "$(dirname "$link")"
    ln -sfn "$installed/Contents/MacOS/kotoctl" "$link"
    echo "已链接 $link"
    case ":$PATH:" in
        *":$HOME/.local/bin:"*) ;;
        *) echo "注意：$HOME/.local/bin 不在 PATH 里。" ;;
    esac
fi
