# kuro shell wrapper + completions for fish.
# Usage: add `source /path/to/contrib/kuro.fish` to ~/.config/fish/config.fish

function kuro
    set -l tmpdir /tmp
    if test -n "$TMPDIR"
        set tmpdir $TMPDIR
    end
    set -l tmp (mktemp "$tmpdir/kuro-cwd.XXXXXX")
    or return 1
    command kuro --cwd-file $tmp $argv
    set -l rc $status
    if test -s $tmp
        set -l dir (cat $tmp)
        if test -d "$dir"
            builtin cd $dir
        end
    end
    rm -f -- $tmp
    return $rc
end

complete -c kuro -s h -l help -d 'Show help'
complete -c kuro -s V -l version -d 'Show version'
complete -c kuro -l config -r -F -d 'Use alternate config file'
complete -c kuro -l write-config -d 'Write default config and exit'
complete -c kuro -l select -r -F -d 'Preselect entry'
complete -c kuro -l cwd-file -r -F -d 'Write final cwd to file'
complete -c kuro -l print-cwd -d 'Print final cwd on exit'
complete -c kuro -l print-selection -d 'Print selected path on exit'
