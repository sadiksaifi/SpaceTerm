if [[ -n "${SPACETERM_BASH_INJECT:-}" ]]; then
    unset SPACETERM_BASH_INJECT
    if [[ -n "${SPACETERM_BASH_ENV+set}" ]]; then
        export ENV="$SPACETERM_BASH_ENV"
        unset SPACETERM_BASH_ENV
    else
        unset ENV
    fi
    set +o posix
    [[ ! -r /etc/profile ]] || source /etc/profile
    if [[ -r "$HOME/.bash_profile" ]]; then
        source "$HOME/.bash_profile"
    elif [[ -r "$HOME/.bash_login" ]]; then
        source "$HOME/.bash_login"
    elif [[ -r "$HOME/.profile" ]]; then
        source "$HOME/.profile"
    fi
fi

# The login profile already set PATH, so the server's own CLI goes first now, with or without
# the rest of the integration. Every other entry keeps its place, empty entries included.
if [[ -n "${SPACETERM_CLI:-}" && -n "${PATH+set}" ]]; then
    _spaceterm_cli_dir="${SPACETERM_CLI%/*}"
    _spaceterm_path="$PATH:"
    _spaceterm_rest=
    while [[ -n "$_spaceterm_path" ]]; do
        _spaceterm_entry="${_spaceterm_path%%:*}"
        _spaceterm_path="${_spaceterm_path#*:}"
        [[ "$_spaceterm_entry" == "$_spaceterm_cli_dir" ]] || _spaceterm_rest="$_spaceterm_rest:$_spaceterm_entry"
    done
    export PATH="$_spaceterm_cli_dir$_spaceterm_rest"
    unset _spaceterm_cli_dir _spaceterm_path _spaceterm_rest _spaceterm_entry
fi

if [[ $- == *i* && "${SPACETERM_SHELL_INTEGRATION_VERSION:-}" == 1 && -z "${_SPACETERM_INTEGRATION_LOADED:-}" ]]; then
    _SPACETERM_INTEGRATION_LOADED=1
    _spaceterm_command_active=0
    # The session's Prompt Owner marks this shell's own prompt markers; only hex is accepted.
    case "${SPACETERM_PROMPT_OWNER:-}" in
        ''|*[!0-9a-f]*) _spaceterm_owner= ;;
        *) _spaceterm_owner=";spaceterm=$SPACETERM_PROMPT_OWNER" ;;
    esac
    # Encode protocol fields bytewise so delimiters and UTF-8 survive OSC parsing.
    _spaceterm_encode() (
        LC_ALL=C
        export LC_ALL
        builtin printf '%s' "$1" | command od -An -v -tx1 | command awk '
            function byte_value(hex, digits) {
                digits = "0123456789abcdef"
                hex = tolower(hex)
                return (index(digits, substr(hex, 1, 1)) - 1) * 16 \
                    + index(digits, substr(hex, 2, 1)) - 1
            }
            {
                for (index_ = 1; index_ <= NF; index_++) {
                    byte = byte_value($index_)
                    if ((byte >= 48 && byte <= 57) \
                            || (byte >= 65 && byte <= 90) \
                            || (byte >= 97 && byte <= 122) \
                            || byte == 45 || byte == 46 || byte == 47 \
                            || byte == 95 || byte == 126) {
                        printf "%c", byte
                    } else {
                        printf "%%%s", toupper($index_)
                    }
                }
            }
        '
    )
    # Bash before 4.4 has a line editor without bracketed paste. A mode a program left on, as a
    # dropped `ssh` session can, would let a pasted command reach its prompt garbled.
    _spaceterm_paste_off=0
    if (( BASH_VERSINFO[0] < 4 || (BASH_VERSINFO[0] == 4 && BASH_VERSINFO[1] < 4) )); then
        _spaceterm_paste_off=1
    fi
    _spaceterm_set_status() {
        return "$1"
    }
    # The person's own PROMPT_COMMAND, which the prompt hook runs after its markers.
    _spaceterm_user_prompt_command=${PROMPT_COMMAND-}
    _spaceterm_prompt() {
        local _spaceterm_status=$?
        if (( _spaceterm_command_active )); then
            printf '\e]133;D;%d%s\a' "$_spaceterm_status" "$_spaceterm_owner"
        fi
        # Before the prompt's marker, so no run is admitted while the mode is still on.
        if (( _spaceterm_paste_off )); then
            printf '\e[?2004l'
        fi
        printf '\e]7;file://localhost%s\a\e]133;A;redraw=last%s\a' "$(_spaceterm_encode "$PWD")" "$_spaceterm_owner"
        _spaceterm_command_active=1
        # The person's PROMPT_COMMAND reads the command's status. Restoring it inside this
        # function fires no ERR trap, and the hook's own status becomes theirs. With `set -e`,
        # a failing status would end the shell, so it stays 0 there.
        [[ $- == *e* ]] || _spaceterm_set_status "$_spaceterm_status"
        eval "$_spaceterm_user_prompt_command"
    }
    PROMPT_COMMAND=_spaceterm_prompt
    PS0='\[\e]133;C'"$_spaceterm_owner"'\a\]'
    PS1="${PS1}\[\e]133;B\a\]"
fi
