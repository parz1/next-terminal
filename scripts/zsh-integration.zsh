# 由 Kototerm 在首次提示符加载，也可手动 source；不写用户配置，不改提示符或按键绑定。
[[ -o interactive ]] || return
autoload -Uz add-zsh-hook

# 按字节做百分号编码，空格、中文、分号等都能无歧义地还原；结果放在 REPLY。
function _kototerm_encode() {
    emulate -L zsh
    local LC_ALL=C
    local text=$1 i byte hex
    REPLY=''
    for (( i = 1; i <= ${#text}; i++ )); do
        byte=${text[i]}
        if [[ $byte == [A-Za-z0-9/._~-] ]]; then
            REPLY+=$byte
        else
            builtin printf -v hex '%%%02X' "'$byte"
            REPLY+=$hex
        fi
    done
}

# 命令开始：先报告命令文字（只取第一行的前 200 个字符，供会话列表显示），再发 OSC 133;C。
function _kototerm_preexec() {
    _kototerm_command_running=1
    local REPLY line=${1%%$'\n'*}
    _kototerm_encode "${line[1,200]}"
    builtin printf '\e]777;kototerm;cmd;%s\a\e]133;C\a' "$REPLY"
}

# OSC 7 报告当前目录，供窗口标题和会话列表显示。
function _kototerm_report_cwd() {
    local REPLY
    _kototerm_encode "$PWD"
    builtin printf '\e]7;file://%s%s\a' "${HOST}" "$REPLY"
}

function _kototerm_precmd() {
    local command_status=$?
    if [[ ${_kototerm_command_running:-0} == 1 ]]; then
        builtin printf '\e]133;D;%d\a' "$command_status"
    fi
    _kototerm_command_running=0
    # 程序被强制结束时来不及复原终端：在提示符前关掉鼠标事件和扩展键盘协议，
    # 否则移动鼠标或按 Ctrl+C 会在命令行里留下乱码。
    builtin printf '\e[?1000l\e[?1002l\e[?1003l\e[?1006l\e[<65535u'
    _kototerm_report_cwd
    builtin printf '\e]133;A\a'
}

# 重复 source 不叠加同名 hook，也不替换用户已有的其他 hook。
add-zsh-hook -d preexec _kototerm_preexec
add-zsh-hook -d precmd _kototerm_precmd
add-zsh-hook preexec _kototerm_preexec
add-zsh-hook precmd _kototerm_precmd
