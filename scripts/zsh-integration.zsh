# 由 Next Terminal 在首次提示符加载，也可手动 source；不写用户配置，不改提示符或按键绑定。
[[ -o interactive ]] || return
autoload -Uz add-zsh-hook

# 按字节做百分号编码，空格、中文、分号等都能无歧义地还原；结果放在 REPLY。
function _next_terminal_encode() {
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
function _next_terminal_preexec() {
    _next_terminal_command_running=1
    local REPLY line=${1%%$'\n'*}
    _next_terminal_encode "${line[1,200]}"
    builtin printf '\e]777;next-terminal;cmd;%s\a\e]133;C\a' "$REPLY"
}

# OSC 7 报告当前目录，供窗口标题和会话列表显示。
function _next_terminal_report_cwd() {
    local REPLY
    _next_terminal_encode "$PWD"
    builtin printf '\e]7;file://%s%s\a' "${HOST}" "$REPLY"
}

function _next_terminal_precmd() {
    local command_status=$?
    if [[ ${_next_terminal_command_running:-0} == 1 ]]; then
        builtin printf '\e]133;D;%d\a' "$command_status"
    fi
    _next_terminal_command_running=0
    _next_terminal_report_cwd
    builtin printf '\e]133;A\a'
}

# 重复 source 不叠加同名 hook，也不替换用户已有的其他 hook。
add-zsh-hook -d preexec _next_terminal_preexec
add-zsh-hook -d precmd _next_terminal_precmd
add-zsh-hook preexec _next_terminal_preexec
add-zsh-hook precmd _next_terminal_precmd
