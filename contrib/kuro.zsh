# kuro shell wrapper + completion for zsh.
# Usage: add `source /path/to/contrib/kuro.zsh` to ~/.zshrc

kuro() {
  local tmp rc dir
  tmp=$(mktemp "${TMPDIR:-/tmp}/kuro-cwd.XXXXXX") || return 1
  command kuro --cwd-file "$tmp" "$@"
  rc=$?
  if [[ -s "$tmp" ]]; then
    dir=$(<"$tmp")
    [[ -d "$dir" ]] && builtin cd -- "$dir"
  fi
  rm -f -- "$tmp"
  return $rc
}

_kuro() {
  _arguments -s \
    '(-h --help)'{-h,--help}'[show help]' \
    '(-V --version)'{-V,--version}'[show version]' \
    '--config[use alternate config file]:file:_files' \
    '--write-config[write default config and exit]' \
    '--select[preselect entry]:path:_files' \
    '--cwd-file[write final cwd to file]:file:_files' \
    '--print-cwd[print final cwd on exit]' \
    '--print-selection[print selected path on exit]' \
    '*:path:_files'
}
if [[ -n "${ZSH_VERSION:-}" ]]; then
  compdef _kuro kuro
fi
