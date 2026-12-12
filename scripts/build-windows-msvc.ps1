param(
    [Parameter(Mandatory = $true)]
    [ValidateSet("x86_64", "arm64")]
    [string]$Arch,

    [Parameter(Mandatory = $true)]
    [string]$Target
)

$ErrorActionPreference = "Stop"
$PSNativeCommandUseErrorActionPreference = $true
Set-StrictMode -Version Latest

$RepoRoot = (Get-Location).Path

# 1. Build mpvx_core.lib (Rust staticlib for MSVC)
Write-Host "::group::Building mpvx_core.lib for $Target"
$env:RUSTFLAGS = "--cfg reqwest_unstable"
cargo build --profile release-small --target $Target -p mpvx-core
$RustLibDir = (Resolve-Path "$RepoRoot\target\$Target\release-small").Path -replace '\\', '/'
$RustLibPath = "$RepoRoot\target\$Target\release-small\mpvx_core.lib"
if (-not (Test-Path $RustLibPath)) {
    throw "Expected Rust staticlib not found at $RustLibPath"
}
Get-Item $RustLibPath | Format-Table Name, Length
Write-Host "::endgroup::"

# 2. Extract exported mpvx_* symbols from mpvx_core.lib so mpv-2.dll re-exports the mpvx C API
Push-Location "$RepoRoot\mpv"

$MpvxRsp = "$RepoRoot\mpv\mpvx_exports.rsp"
$mpvxSyms = @()
if (Get-Command llvm-nm -ErrorAction SilentlyContinue) {
    $mpvxSyms = (& llvm-nm --defined-only --extern-only $RustLibPath |
        ForEach-Object {
            if ($_ -match '\s+[A-Z]\s+(mpvx_[A-Za-z0-9_]+)$') { $Matches[1] }
        } | Sort-Object -Unique)
}
if ($mpvxSyms.Count -eq 0) {
    # Fallback: parse function prototypes from include/mpvx.h
    $mpvxSyms = (Get-Content "$RepoRoot\include\mpvx.h" |
        ForEach-Object {
            if ($_ -match '\b(mpvx_[a-z0-9_]+)\s*\(') { $Matches[1] }
        } | Sort-Object -Unique)
}
$mpvxSyms | ForEach-Object { "/EXPORT:$_" } | Set-Content -Path $MpvxRsp -Encoding Ascii
Write-Host "Prepared $MpvxRsp with $($mpvxSyms.Count) mpvx_* exports"

# 3. Ensure libmpv builds as a shared DLL (mpv-2.dll + mpv.lib) while keeping all subprojects static
$MpvxRspFwd = $MpvxRsp -replace '\\', '/'
$pyPatch = @'
import sys, pathlib
p = pathlib.Path(sys.argv[1])
rsp = sys.argv[2]
txt = p.read_text(encoding="utf-8")
old = "libmpv = library('mpv',"
new = "libmpv = shared_library('mpv',"
if old in txt:
    txt = txt.replace(old, new, 1)
target_arg = "link_args: cc.get_supported_link_arguments(['-Wl,-Bsymbolic']),"
replacement_arg = f"link_args: cc.get_supported_link_arguments(['-Wl,-Bsymbolic']) + ['-Wl,@{rsp}'],"
if target_arg in txt:
    txt = txt.replace(target_arg, replacement_arg, 1)
p.write_text(txt, encoding="utf-8")
'@
python -c $pyPatch "$RepoRoot\mpv\meson.build" "$MpvxRspFwd"

# 4. Update Meson WrapDB and download official mpv MSVC subprojects
Write-Host "::group::Preparing Meson wraps & subprojects"
meson wrap update-db
meson wrap install expat
meson wrap install harfbuzz
meson wrap install libpng
meson wrap install zlib

$subprojects = "subprojects"
if (-not (Test-Path $subprojects)) {
    New-Item -Path $subprojects -ItemType Directory | Out-Null
}

$amfVersion = "1.5.0"
$amfUrl = "https://github.com/GPUOpen-LibrariesAndSDKs/AMF/releases/download/v$amfVersion/AMF-headers-v$amfVersion.tar.gz"
$amfArchive = "AMF-headers-v$amfVersion.tar.gz"
$amfExtractPath = "$subprojects/amf-headers"
if (-not (Test-Path $amfArchive)) {
    Invoke-WebRequest -Uri $amfUrl -OutFile $amfArchive
}
if (-not (Test-Path "$amfExtractPath/AMF")) {
    New-Item -Path $amfExtractPath -ItemType Directory -Force | Out-Null
    tar -xzf $amfArchive --strip-components=1 -C $amfExtractPath
}
$amfExtractPath = (Resolve-Path $amfExtractPath).Path -replace '\\', '/'

$vapoursynthVersion = "80"
$vapoursynthArchive = "vapoursynth-R$vapoursynthVersion.tar.gz"
if (-not (Test-Path $vapoursynthArchive)) {
    Invoke-WebRequest -Uri "https://github.com/vapoursynth/vapoursynth/archive/refs/tags/R$vapoursynthVersion.tar.gz" -OutFile $vapoursynthArchive
}
if (-not (Test-Path "$subprojects/vapoursynth/include")) {
    New-Item -Path "$subprojects/vapoursynth" -ItemType Directory -Force | Out-Null
    tar -xzf $vapoursynthArchive --strip-components=1 -C "$subprojects/vapoursynth" "vapoursynth-R$vapoursynthVersion/include"
}
Set-Content -Path "$subprojects/vapoursynth/meson.build" -Value @"
project('vapoursynth', version: '$vapoursynthVersion')
meson.override_dependency('vapoursynth', declare_dependency(include_directories: 'include'))
"@

if (-not (Test-Path "$subprojects/shaderc_cmake")) {
    git clone https://github.com/google/shaderc --depth 1 $subprojects/shaderc_cmake
    Set-Content -Path "$subprojects/shaderc_cmake/p.diff" -Value @'
diff --git a/third_party/CMakeLists.txt b/third_party/CMakeLists.txt
index 9e9d8b1..fecab91 100644
--- a/third_party/CMakeLists.txt
+++ b/third_party/CMakeLists.txt
@@ -92,7 +92,11 @@ if (NOT TARGET glslang)
       # Glslang tests are off by default. Turn them on if testing Shaderc.
       set(GLSLANG_TESTS ON)
     endif()
-    set(GLSLANG_ENABLE_INSTALL $<NOT:${SKIP_GLSLANG_INSTALL}>)
+    if (SKIP_GLSLANG_INSTALL)
+      set(GLSLANG_ENABLE_INSTALL OFF)
+    else()
+      set(GLSLANG_ENABLE_INSTALL ON)
+    endif()
     set(ENABLE_HLSL "${SHADERC_ENABLE_HLSL}")
     add_subdirectory(${SHADERC_GLSLANG_DIR} glslang)
   endif()
'@
    git -C $subprojects/shaderc_cmake apply --ignore-whitespace p.diff
}
if (-not (Test-Path "$subprojects/shaderc")) {
    New-Item -Path "$subprojects/shaderc" -ItemType Directory | Out-Null
}
Set-Content -Path "$subprojects/shaderc/meson.build" -Value @"
project('shaderc', 'cpp', version: '2024.1')

python = find_program('python3')
run_command(python, '../shaderc_cmake/utils/git-sync-deps', check: true)

run_command(python,
    '../shaderc_cmake/third_party/spirv-tools/utils/update_build_version.py',
    '../shaderc_cmake/third_party/spirv-tools/CHANGES',
    '../shaderc_cmake/third_party/spirv-tools/build-version.inc',
    check: true)

cmake = import('cmake')
opts = cmake.subproject_options()
opts.add_cmake_defines({
    'CMAKE_MSVC_RUNTIME_LIBRARY': 'MultiThreaded',
    'CMAKE_POLICY_DEFAULT_CMP0091': 'NEW',
    'SHADERC_SKIP_INSTALL': 'ON',
    'SHADERC_SKIP_TESTS': 'ON',
    'SHADERC_SKIP_EXAMPLES': 'ON',
    'SHADERC_SKIP_COPYRIGHT_CHECK': 'ON'
})
shaderc_proj = cmake.subproject('shaderc_cmake', options: opts)
shaderc_dep = declare_dependency(dependencies: [
    shaderc_proj.dependency('shaderc'),
    shaderc_proj.dependency('shaderc_util'),
    shaderc_proj.dependency('SPIRV-Tools-static'),
    shaderc_proj.dependency('SPIRV-Tools-opt'),
    shaderc_proj.dependency('glslang'),
])
meson.override_dependency('shaderc', shaderc_dep)
"@

if (-not (Test-Path "$subprojects/spirv-cross-c-shared")) {
    New-Item -Path "$subprojects/spirv-cross-c-shared" -ItemType Directory | Out-Null
}
Set-Content -Path "$subprojects/spirv-cross-c-shared/meson.build" -Value @"
project('spirv-cross', 'cpp', version: '0.59.0')
cmake = import('cmake')
opts = cmake.subproject_options()
opts.add_cmake_defines({
    'CMAKE_MSVC_RUNTIME_LIBRARY': 'MultiThreaded',
    'CMAKE_POLICY_DEFAULT_CMP0091': 'NEW',
    'SPIRV_CROSS_EXCEPTIONS_TO_ASSERTIONS': 'ON',
    'SPIRV_CROSS_CLI': 'OFF',
    'SPIRV_CROSS_ENABLE_TESTS': 'OFF',
    'SPIRV_CROSS_ENABLE_MSL': 'OFF',
    'SPIRV_CROSS_ENABLE_CPP': 'OFF',
    'SPIRV_CROSS_ENABLE_REFLECT': 'OFF',
    'SPIRV_CROSS_ENABLE_UTIL': 'OFF',
})
spirv_cross_proj = cmake.subproject('spirv-cross', options: opts)
spirv_cross_c_dep = declare_dependency(dependencies: [
    spirv_cross_proj.dependency('spirv-cross-c'),
    spirv_cross_proj.dependency('spirv-cross-core'),
    spirv_cross_proj.dependency('spirv-cross-glsl'),
    spirv_cross_proj.dependency('spirv-cross-hlsl'),
])
meson.override_dependency('spirv-cross-c-shared', spirv_cross_c_dep)
"@

if (-not (Test-Path "$subprojects/vulkan")) {
    New-Item -Path "$subprojects/vulkan" -ItemType Directory | Out-Null
}
Set-Content -Path "$subprojects/vulkan/meson.build" -Value @"
project('vulkan', 'cpp', version: '1.3.285')
cmake = import('cmake')
opts = cmake.subproject_options()
opts.add_cmake_defines({
    'UPDATE_DEPS': 'ON',
    'USE_GAS': 'ON',
})
opts.append_link_args(['-lcfgmgr32', '-Wl,/def:../subprojects/vulkan-loader/loader/vulkan-1.def'], target: 'vulkan')
vulkan_proj = cmake.subproject('vulkan-loader', options: opts)
vulkan_dep = vulkan_proj.dependency('vulkan')
meson.override_dependency('vulkan', vulkan_dep)
"@

if (-not (Test-Path "$subprojects/libjxl")) {
    New-Item -Path "$subprojects/libjxl" -ItemType Directory | Out-Null
}
Set-Content -Path "$subprojects/libjxl/meson.build" -Value @"
project('libjxl', 'cpp', version: '0.12.0')
cmake = import('cmake')
opts = cmake.subproject_options()
opts.add_cmake_defines({
    'CMAKE_MSVC_RUNTIME_LIBRARY': 'MultiThreaded',
    'BUILD_SHARED_LIBS': 'OFF',
    'BUILD_TESTING': 'OFF',
    'JPEGXL_ENABLE_TOOLS': 'OFF',
    'JPEGXL_ENABLE_BENCHMARK': 'OFF',
    'JPEGXL_ENABLE_EXAMPLES': 'OFF',
    'JPEGXL_ENABLE_MANPAGES': 'OFF',
    'JPEGXL_ENABLE_DOXYGEN': 'OFF',
})
libjxl_proj = cmake.subproject('libjxl-cmake', options: opts)
libjxl_dep = declare_dependency(dependencies: [
    libjxl_proj.dependency('jxl'),
    libjxl_proj.dependency('jxl_base'),
    libjxl_proj.dependency('jxl_cms'),
    libjxl_proj.dependency('hwy'),
    libjxl_proj.dependency('brotlicommon'),
    libjxl_proj.dependency('brotlidec'),
    libjxl_proj.dependency('brotlienc'),
])
meson.override_dependency('libjxl', libjxl_dep)
libjxl_threads_dep = libjxl_proj.dependency('jxl_threads')
meson.override_dependency('libjxl_threads', libjxl_threads_dep)
"@

if (-not (Test-Path "$subprojects/aom")) {
    New-Item -Path "$subprojects/aom" -ItemType Directory | Out-Null
}
Set-Content -Path "$subprojects/aom/meson.build" -Value @"
project('aom', 'cpp', version: '3.13.1')
cmake = import('cmake')
opts = cmake.subproject_options()
opts.add_cmake_defines({
    'CMAKE_MSVC_RUNTIME_LIBRARY': 'MultiThreaded',
    'BUILD_SHARED_LIBS': 'OFF',
    'BUILD_TESTING': 'OFF',
})
aom_proj = cmake.subproject('aom-cmake', options: opts)
aom_dep = aom_proj.dependency('aom')
meson.override_dependency('aom', aom_dep)
"@

$projects = @(
    @{
        Path = "$subprojects/ffmpeg.wrap"
        URL = "https://gitlab.freedesktop.org/gstreamer/meson-ports/ffmpeg.git"
        Revision = "meson-9.0"
        Provides = @(
            "dependency_names = libavcodec, libavdevice, libavfilter, libavformat, libavutil, libswresample, libswscale"
            "program_names = ffmpeg"
        )
    },
    @{
        Path = "$subprojects/libass.wrap"
        URL = "https://github.com/libass/libass"
        Revision = "master"
    },
    @{
        Path = "$subprojects/libplacebo.wrap"
        URL = "https://code.videolan.org/videolan/libplacebo.git"
        Revision = "master"
    },
    @{
        Path = "$subprojects/dav1d.wrap"
        URL = "https://code.videolan.org/videolan/dav1d"
        Revision = "master"
        Provides = @(
            "dav1d = dav1d_dep"
        )
    },
    @{
        Path = "$subprojects/spirv-cross.wrap"
        URL = "https://github.com/KhronosGroup/SPIRV-Cross"
        Revision = "main"
        Method = "cmake"
    },
    @{
        Path = "$subprojects/vulkan-loader.wrap"
        URL = "https://github.com/KhronosGroup/Vulkan-Loader"
        Revision = "v1.4.369"
        Method = "cmake"
    },
    @{
        Path = "$subprojects/libjxl-cmake.wrap"
        URL = "https://github.com/libjxl/libjxl"
        Revision = "main"
    },
    @{
        Path = "$subprojects/aom-cmake.wrap"
        URL = "https://aomedia.googlesource.com/aom"
        Revision = "b64bd5b78635440b68dc7e62c26957be0be6b7cf"
    }
)

foreach ($project in $projects) {
    $content = @"
[wrap-git]
url = $($project.URL)
revision = $($project.Revision)
depth = 1
clone-recursive = true
"@
    if ($project.ContainsKey('Method')) {
        $content += "`nmethod = $($project.Method)"
    }
    if ($project.ContainsKey('Provides')) {
        $provide = "[provide]`n$($project.Provides -join "`n")"
        $content += "`n$provide"
    }
    Set-Content -Path $project.Path -Value $content
}
Write-Host "::endgroup::"

# 5. Configure & build mpv.exe, mpv.com, mpv-2.dll, mpv.lib, and PDBs
Write-Host "::group::Configuring & compiling MSVC mpv + libmpv + mpvx"
meson setup build `
    --buildtype=debugoptimized `
    --wrap-mode=forcefallback `
    -Ddefault_library=static `
    -Dc_args="-I$amfExtractPath" `
    -Dlibmpv=true `
    -Dcplayer=true `
    -Dtests=false `
    -Dgpl=true `
    -Dffmpeg:gpl=enabled `
    -Dffmpeg:tests=disabled `
    -Dffmpeg:programs=disabled `
    -Dffmpeg:sdl2=disabled `
    -Dffmpeg:vulkan=auto `
    -Dffmpeg:libdav1d=enabled `
    -Dffmpeg:libjxl=enabled `
    -Dffmpeg:libaom=enabled `
    -Dharfbuzz:freetype=enabled `
    -Dlcms2:fastfloat=true `
    -Dlcms2:jpeg=disabled `
    -Dlcms2:tiff=disabled `
    -Dlibass:test=disabled `
    -Dlibjpeg-turbo:tests=disabled `
    -Dlibusb:tests=false `
    -Dlibusb:examples=false `
    -Dlibplacebo:demos=false `
    -Dlibplacebo:lcms=enabled `
    -Dlibplacebo:shaderc=enabled `
    -Dlibplacebo:tests=false `
    -Dlibplacebo:vulkan=enabled `
    -Dlibplacebo:d3d11=enabled `
    -Dlibpsl:tests=false `
    -Dxxhash:inline-all=true `
    -Dxxhash:cli=false `
    -Dluajit:amalgam=true `
    -Damf=enabled `
    -Dd3d11=enabled `
    -Dsubrandr=disabled `
    -Dvapoursynth=enabled `
    -Dvulkan=enabled `
    -Djavascript=enabled `
    -Dwin32-smtc=enabled `
    -Dlua=luajit `
    -Ddrm=disabled `
    -Dlibarchive=disabled `
    -Drubberband=disabled `
    -Dwayland=disabled `
    -Dx11=disabled `
    -Dmpvx_libdir="$RustLibDir"

$pyTarget = @'
import json, os, subprocess
ts = json.loads(subprocess.check_output(["meson", "introspect", "build", "--targets"]))
for t in ts:
    if t.get("name") == "mpv" and t.get("type") == "shared library":
        print(os.path.basename(t["filename"][0]))
        break
'@
$DllTarget = (python -c $pyTarget).Trim()
if (-not $DllTarget) { throw "Could not find libmpv shared library target in meson introspect output" }
Write-Host "Building Ninja targets: mpv.exe mpv.com $DllTarget"
ninja -C build mpv.exe mpv.com $DllTarget
Copy-Item .\build\subprojects\vulkan-loader\vulkan.dll .\build\vulkan-1.dll -Force
Copy-Item .\etc\mpv-*.bat .\build\ -Force
.\build\mpv.com --version --no-config
Write-Host "::endgroup::"

# 6. Package player, SDK, and PDB zips
Write-Host "::group::Packaging MSVC player, SDK & PDB zips"
$PlayerStage = "$RepoRoot\dist\mpvx-windows-$Arch-msvc"
$SdkStage    = "$RepoRoot\dist\mpvx-windows-$Arch-msvc-sdk"
$PdbStage    = "$RepoRoot\dist\mpvx-windows-$Arch-msvc-pdb"
foreach ($d in @($PlayerStage, $SdkStage, $PdbStage)) {
    if (Test-Path $d) { Remove-Item $d -Recurse -Force }
    New-Item -Path $d -ItemType Directory -Force | Out-Null
}
New-Item -Path "$SdkStage\include\mpv" -ItemType Directory -Force | Out-Null

# Player zip (matches official mpv-*-pc-windows-msvc.zip)
Copy-Item .\build\mpv.exe, .\build\mpv.com, .\build\vulkan-1.dll, .\build\mpv-*.bat, .\LICENSE.GPL $PlayerStage\ -Force

# SDK zip (mpv-2.dll + mpv.lib + mpv.def + vulkan-1.dll + headers)
$MpvDll = Get-ChildItem .\build\*mpv*.dll | Select-Object -First 1
if (-not $MpvDll) { throw "Built libmpv DLL not found in build/" }
Copy-Item $MpvDll.FullName $SdkStage\ -Force
Copy-Item .\build\vulkan-1.dll, .\LICENSE.GPL $SdkStage\ -Force
Copy-Item .\include\mpv\*.h "$SdkStage\include\mpv\" -Force
Copy-Item "$RepoRoot\include\mpvx.h" "$SdkStage\include\" -Force

# Generate mpv.def from the PE export table of mpv-2.dll
$pyDef = @'
import struct, sys
dll_path, def_path, dll_name = sys.argv[1], sys.argv[2], sys.argv[3]
data = open(dll_path, "rb").read()
pe_off = struct.unpack_from("<I", data, 0x3C)[0]
num_sections = struct.unpack_from("<H", data, pe_off + 6)[0]
opt_size = struct.unpack_from("<H", data, pe_off + 20)[0]
opt_off = pe_off + 24
magic = struct.unpack_from("<H", data, opt_off)[0]
exp_rva, _ = struct.unpack_from("<II", data, opt_off + (112 if magic == 0x20B else 96))
sec_off = opt_off + opt_size
sections = []
for i in range(num_sections):
    off = sec_off + i * 40
    vsize, va, rsize, roff = struct.unpack_from("<IIII", data, off + 8)
    sections.append((va, max(vsize, rsize), roff))
def rva_to_off(rva):
    for va, sz, roff in sections:
        if va <= rva < va + sz:
            return roff + (rva - va)
    raise ValueError(f"RVA 0x{rva:x} not mapped")
def read_cstr(off):
    return data[off:data.index(b"\0", off)].decode("ascii", errors="replace")
names = []
if exp_rva:
    eo = rva_to_off(exp_rva)
    num_names = struct.unpack_from("<I", data, eo + 24)[0]
    names_rva = struct.unpack_from("<I", data, eo + 32)[0]
    names_off = rva_to_off(names_rva)
    for i in range(num_names):
        nrva = struct.unpack_from("<I", data, names_off + i * 4)[0]
        names.append(read_cstr(rva_to_off(nrva)))
with open(def_path, "w", newline="\n") as f:
    f.write(f"LIBRARY {dll_name}\nEXPORTS\n")
    for n in sorted(set(names)):
        f.write(f"    {n}\n")
print(f"Generated {def_path} with {len(names)} exported symbols")
'@
python -c $pyDef "$SdkStage\$($MpvDll.Name)" "$SdkStage\mpv.def" "$($MpvDll.Name)"

# Generate MSVC import library (mpv.lib) directly from mpv.def targeting mpv-2.dll (NEVER mpv.exe!)
$LibMachine = if ($Arch -eq "arm64") { "ARM64" } else { "X64" }
& lib.exe /NOLOGO "/MACHINE:$LibMachine" "/DEF:$SdkStage\mpv.def" "/OUT:$SdkStage\mpv.lib"
Remove-Item "$SdkStage\mpv.exp" -ErrorAction SilentlyContinue

# Hard verification: assert mpv.lib imports mpv-2.dll and NOT mpv.exe
$pyVerifyLib = @'
import re, sys
lib_path, expected_dll = sys.argv[1], sys.argv[2].lower()
raw = open(lib_path, "rb").read()
targets = sorted(set(m.decode("ascii", "ignore").lower() for m in re.findall(rb"[A-Za-z0-9_.-]+\.(?:dll|exe)", raw, re.I)))
print(f"Verified {lib_path} import targets: {targets}")
assert expected_dll in targets, f"Expected {expected_dll} in {lib_path}, got {targets}"
assert "mpv.exe" not in targets, f"BUG: {lib_path} points to mpv.exe! ({targets})"
'@
python -c $pyVerifyLib "$SdkStage\mpv.lib" "$($MpvDll.Name)"

# PDB zip (mpv.pdb + mpv-2.pdb)
Get-ChildItem .\build\*mpv*.pdb | ForEach-Object { Copy-Item $_.FullName $PdbStage\ -Force }

# Zip all 3 archives via Python
$pyZip = @'
import zipfile, os, sys
pairs = [(sys.argv[i], sys.argv[i+1]) for i in range(1, len(sys.argv), 2)]
for stage, out_name in pairs:
    with zipfile.ZipFile(out_name, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as zf:
        for root, _, files in os.walk(stage):
            for fn in sorted(files):
                full = os.path.join(root, fn)
                rel = os.path.relpath(full, stage)
                zf.write(full, arcname=rel)
    print(f"Created {out_name} ({os.path.getsize(out_name)/(1024*1024):.2f} MB)")
'@
python -c $pyZip `
    $PlayerStage "$RepoRoot\mpvx-windows-$Arch-msvc.zip" `
    $SdkStage    "$RepoRoot\mpvx-windows-$Arch-msvc-sdk.zip" `
    $PdbStage    "$RepoRoot\mpvx-windows-$Arch-msvc-pdb.zip"

Pop-Location
Write-Host "::endgroup::"
