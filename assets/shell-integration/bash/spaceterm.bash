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

if [[ $- == *i* && "$SPACETERM_SHELL_INTEGRATION_VERSION" == 1 && -z "${_SPACETERM_INTEGRATION_LOADED:-}" ]]; then
    _SPACETERM_INTEGRATION_LOADED=1
    _spaceterm_command_active=0
    # The session's Prompt Owner marks this shell's own prompt markers; only hex is accepted.
    case "${SPACETERM_PROMPT_OWNER:-}" in
        ''|*[!0-9a-f]*) _spaceterm_owner= ;;
        *) _spaceterm_owner=";spaceterm=$SPACETERM_PROMPT_OWNER" ;;
    esac
    # Encode protocol fields bytewise so delimiters and UTF-8 survive OSC parsing. The result
    # goes in `_spaceterm_encoded`, which the caller declares local. A field of safe bytes, or a
    # short one, is encoded without a process.
    _spaceterm_encode() {
        builtin local LC_ALL=C _spaceterm_input="$1" _spaceterm_char _spaceterm_hex \
            _spaceterm_index || builtin return 0
        case $_spaceterm_input in
            *[!0-9A-Za-z._~/-]*) ;;
            *) _spaceterm_encoded=$_spaceterm_input; builtin return 0 ;;
        esac
        # Encoding byte by byte in the shell grows faster than the pipeline for a long field. Under
        # function tracing, a DEBUG trap the person set would also run for every byte. A failed
        # pipeline leaves the field empty and the shell running, even under errexit.
        if (( ${#_spaceterm_input} > 128 )) || [[ $- == *T* ]] || builtin shopt -q extdebug; then
            _spaceterm_encoded=$(_spaceterm_encode_long "$_spaceterm_input") || _spaceterm_encoded=
            builtin return 0
        fi
        _spaceterm_encoded=
        for (( _spaceterm_index = 0; _spaceterm_index < ${#_spaceterm_input}; _spaceterm_index++ )); do
            _spaceterm_char=${_spaceterm_input:_spaceterm_index:1}
            case $_spaceterm_char in
                [0-9A-Za-z._~/-]) _spaceterm_encoded+=$_spaceterm_char ;;
                *)
                    # Bash 3.2 reads a byte above 127 as negative.
                    builtin printf -v _spaceterm_hex '%d' "'$_spaceterm_char"
                    builtin printf -v _spaceterm_hex '%%%02X' "$(( _spaceterm_hex & 255 ))"
                    _spaceterm_encoded+=$_spaceterm_hex
                    ;;
            esac
        done
        builtin return 0
    }
    _spaceterm_encode_long() (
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
    _spaceterm_prompt() {
        local status=$?
        if (( _spaceterm_command_active )); then
            printf '\e]133;D;%d%s\a' "$status" "$_spaceterm_owner"
        fi
        builtin local _spaceterm_encoded=
        _spaceterm_encode "$PWD"
        printf '\e]7;file://localhost%s\a\e]133;A;redraw=last%s\a' "$_spaceterm_encoded" "$_spaceterm_owner"
        _spaceterm_command_active=1
    }
    PROMPT_COMMAND="_spaceterm_prompt${PROMPT_COMMAND:+;$PROMPT_COMMAND}"
    PS0='\[\e]133;C'"$_spaceterm_owner"'\a\]'
    PS1="${PS1}\[\e]133;B\a\]"
fi
