#!/usr/bin/env fish
# Are these holes enough for CUDA in xin's sandbox (D-197)? NixOS with an NVIDIA GPU.
#
#     fish tools/gpu_holes.fish [nixpkgs flake ref]
#
# Runs a small kernel in a bwrap sandbox like a build job's, once without and once with
# /dev/nvidia* and /run/opengl-driver. Changes nothing but (perhaps) fetching python3 and
# bubblewrap into the Nix store. The flake ref (default `nixpkgs`) picks the job's glibc: try an
# old one, to see whether the host's driver still loads.

set -l nixpkgs nixpkgs
set -q argv[1]; and set nixpkgs $argv[1]

set -l devices /dev/nvidia*
if test (count $devices) -eq 0
    echo "no /dev/nvidia* on this host" >&2
    exit 1
end
if not test -e /run/opengl-driver/lib/libcuda.so.1
    echo "no /run/opengl-driver/lib/libcuda.so.1 on this host" >&2
    exit 1
end

set -l python (nix build --no-link --print-out-paths $nixpkgs#python3); or exit 1
set -l bwrap (command -s bwrap)
or set bwrap (nix build --no-link --print-out-paths nixpkgs#bubblewrap)/bin/bwrap
or exit 1

set -l work (mktemp -d); or exit 1
printf '%s\n' '
import ctypes as c, sys
try:
    cuda = c.CDLL("/run/opengl-driver/lib/libcuda.so.1")
except OSError as e:
    sys.exit(f"libcuda: {e}")

def call(name, *args):
    r = getattr(cuda, name)(*args)
    if r:
        sys.exit(f"{name}: CUDA error {r}")

# Adds 41 to an integer: compiled by the driver (PTX), so its compiler is tested, too.
ptx = b"""
.version 6.4
.target sm_60
.address_size 64
.visible .entry add41(.param .u64 at)
{
    .reg .b64 %a;
    .reg .b32 %v;
    ld.param.u64 %a, [at];
    ld.global.u32 %v, [%a];
    add.u32 %v, %v, 41;
    st.global.u32 [%a], %v;
    ret;
}
"""
n, version = c.c_int(), c.c_int()
call("cuInit", 0)
call("cuDriverGetVersion", c.byref(version))
call("cuDeviceGetCount", c.byref(n))
print(f"CUDA {version.value}, {n.value} device(s)")
for i in range(n.value):
    dev, name = c.c_int(), c.create_string_buffer(100)
    ctx, mod, fn = c.c_void_p(), c.c_void_p(), c.c_void_p()
    at, out = c.c_uint64(), c.c_uint32()
    call("cuDeviceGet", c.byref(dev), i)
    call("cuDeviceGetName", name, 100, dev)
    call("cuCtxCreate_v2", c.byref(ctx), 0, dev)
    call("cuModuleLoadData", c.byref(mod), ptx)
    call("cuModuleGetFunction", c.byref(fn), mod, b"add41")
    call("cuMemAlloc_v2", c.byref(at), c.c_size_t(4))
    call("cuMemsetD32_v2", at, c.c_uint32(1), c.c_size_t(1))
    params = (c.c_void_p * 1)(c.cast(c.pointer(at), c.c_void_p))
    call("cuLaunchKernel", fn, 1, 1, 1, 1, 1, 1, 0, None, params, None)
    call("cuMemcpyDtoH_v2", c.byref(out), at, c.c_size_t(4))
    call("cuCtxDestroy_v2", ctx)
    if out.value != 42:
        sys.exit(f"{name.value.decode()}: wrong result {out.value}")
    print(f"{name.value.decode()}: ok")
if not n.value:
    sys.exit("no device")
' >$work/gpu.py

set -l base --unshare-all --die-with-parent --new-session --clearenv \
    --hostname xin --uid 1000 --gid 100 --proc /proc --dev /dev --dir /homeless \
    --setenv HOME /homeless --setenv TMPDIR /tmp --setenv CUDA_CACHE_DISABLE 1 \
    --bind $work /tmp
for p in (nix-store -qR $python)
    set -a base --ro-bind $p $p
end

set -l holes
for d in $devices # /dev/nvidia-caps is a directory: --dev-bind takes both
    set -a holes --dev-bind $d $d
end
set -l driver (realpath /run/opengl-driver)
for p in (nix-store -qR $driver)
    set -a holes --ro-bind $p $p
end
set -a holes --ro-bind $driver /run/opengl-driver

set -l job --remount-ro / --chdir /tmp -- $python/bin/python3 /tmp/gpu.py

echo "devices: $devices"
echo "driver:  $driver"
test -r /proc/driver/nvidia/version; and cat /proc/driver/nvidia/version
echo
echo "without holes (should fail to load libcuda):"
$bwrap $base $job
echo
echo "with holes:"
$bwrap $base $holes $job
set -l result $status
rm -r $work

echo
if test $result -eq 0
    echo "enough: /dev/nvidia* and /run/opengl-driver"
else
    echo "not enough: exit code $result"
end
echo "CDI files:"
set -l cdi /etc/cdi/* /run/cdi/*
if test (count $cdi) -gt 0
    printf '  %s\n' $cdi
else
    echo "  none (NixOS: hardware.nvidia-container-toolkit.enable = true)"
end
exit $result
