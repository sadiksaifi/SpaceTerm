# macOS's /bin/bash 3.2 reads this file as its login profile, because SpaceTerm points HOME at
# this directory. It runs no startup file through ENV, so this is the only file that can run
# after the login profile. It and the Bash file it runs keep to Bash 3.2 syntax.

# Restore the person's HOME first, and the history file Bash named from this directory.
_spaceterm_home=$HOME
if [ "${SPACETERM_BASH_HOME+set}" = set ]; then
    HOME=$SPACETERM_BASH_HOME
    export HOME
    unset SPACETERM_BASH_HOME
fi
[ "${HISTFILE-}" != "$_spaceterm_home/.bash_history" ] || HISTFILE=$HOME/.bash_history
# SpaceTerm's Bash file sits beside this file's directory.
_spaceterm_integration=${_spaceterm_home%/*}/bash/spaceterm.bash
unset _spaceterm_home

# The login profile Bash itself would read: the first of these that is readable.
if [ -r "$HOME/.bash_profile" ]; then
    . "$HOME/.bash_profile"
elif [ -r "$HOME/.bash_login" ]; then
    . "$HOME/.bash_login"
elif [ -r "$HOME/.profile" ]; then
    . "$HOME/.profile"
fi

# SpaceTerm's Bash file puts the server's own CLI first on PATH again and, with shell
# integration on, marks this shell's prompts.
[ ! -r "$_spaceterm_integration" ] || . "$_spaceterm_integration"
unset _spaceterm_integration
