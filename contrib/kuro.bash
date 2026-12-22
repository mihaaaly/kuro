# kuro shell wrapper + completions for bash.
# Usage: add `source /path/to/contrib/kuro.bash` to ~/.bashrc

kuro() {
  local tmp rc dir
  tmp="$(mktemp "${TMPDIR:-/tmp}/kuro-cwd.XXXXXX")" || return 1
  command kuro --cwd-file "$tmp" "$@"
  rc=$?
  if [ -s "$tmp" ]; then
    dir="$(cat -- "$tmp")" && [ -d "$dir" ] && builtin cd -- "$dir"
  fi
  rm -f -- "$tmp"
  return "$rc"
}

_kuro_complete() {
  local cur prev
  cur="${COMP_WORDS[COMP_CWORD]}"
  prev="${COMP_WORDS[COMP_CWORD-1]}"
  case "$prev" in
    --config|--cwd-file|--select)
      COMPREPLY=($(compgen -f -- "$cur"))
      return 0
      ;;
  esac
  if [[ "$cur" == -* ]]; then
    COMPREPLY=($(compgen -W "--help --version --config --write-config --select --cwd-file --print-cwd --print-selection" -- "$cur"))
  else
    COMPREPLY=($(compgen -f -- "$cur"))
  fi
}
complete -F _kuro_complete kuro
