# Builds xin and the Python spike (release) and puts both on PATH.
# Usage: source tools/dev-env.fish
# The target directory is asked from cargo, so ~/.cargo/config.toml and CARGO_TARGET_DIR apply.

function __xin_dev_env
    set -l root (path resolve (path dirname (status filename))/..)

    # cargo's target directory for the workspace/crate in $argv[1] (run from there, so a
    # relative target-dir resolves as it does for the build)
    function __xin_target_dir -V root
        pushd $argv[1]
        nix develop $root --command cargo metadata --format-version 1 --no-deps 2>/dev/null \
            | string match -rg '"target_directory":"([^"]*)"'
        popd
    end

    echo "== building xin" >&2
    pushd $root/xin
    nix develop $root --command cargo build --release
    or begin
        popd
        return 1
    end
    popd
    set -l xin_bin (__xin_target_dir $root/xin)/release

    echo "== building the python spike" >&2
    $root/spikes/python-graph/build.sh
    or return 1
    set -l spike_bin (__xin_target_dir $root/spikes/python-graph)/release
    functions -e __xin_target_dir

    fish_add_path --global --move --path $xin_bin $spike_bin
    set -gx XIN $xin_bin/xin # the spike runs this for IFD rounds
    set -gx XIN_BOOTSTRAP (nix develop $root --command sh -c 'echo $XIN_BOOTSTRAP' 2>/dev/null)

    echo "xin:          "(command -s xin) >&2
    echo "xin-py-spike: "(command -s xin-py-spike) >&2
end

__xin_dev_env
functions -e __xin_dev_env __xin_target_dir
