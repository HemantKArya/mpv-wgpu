cargo = find_program('cargo', native: true)
rust_target = get_option('rust-target')
rust_compiler = meson.get_compiler('c')
rust_archive = 'libmpvx_core.a'
if host_machine.system() == 'windows' and rust_compiler.get_argument_syntax() == 'msvc'
    rust_archive = 'mpvx_core.lib'
endif

rust_crates = ['audio', 'cache', 'ipc', 'net', 'parse']
rust_install_archive = get_option('libmpv') and get_option('default_library') != 'shared'
rust_install_dirs = [get_option('libdir')]
rust_headers = []
foreach crate : rust_crates
    rust_headers += 'mpv_' + crate + '.h'
    rust_install_dirs += false
endforeach

rust_build = custom_target('mpvx-core',
    output: [rust_archive] + rust_headers,
    command: [python, files('build.py'), cargo, source_root / '..',
              build_root / 'cargo', rust_target, '@OUTDIR@', rust_archive,
              get_option('rust-http3') ? 'http3' : ''] + rust_crates,
    install: rust_install_archive,
    install_dir: rust_install_dirs,
    build_always_stale: true,
    console: true,
)

rust_system_deps = []
system_libraries = []
if host_machine.system() == 'windows'
    system_libraries = ['ws2_32', 'userenv', 'bcrypt', 'ntdll', 'advapi32',
                        'crypt32', 'secur32', 'ncrypt', 'iphlpapi', 'kernel32',
                        'synchronization', 'dbghelp']
elif host_machine.system() == 'darwin' or host_machine.system() == 'ios'
    rust_system_deps += dependency('appleframeworks', modules: ['CoreFoundation', 'Security'])
elif host_machine.system() == 'android'
    system_libraries = ['log', 'dl', 'm']
else
    rust_system_deps += dependency('threads')
    system_libraries = ['dl', 'm']
endif
foreach name : system_libraries
    dep = rust_compiler.find_library(name, required: false)
    if dep.found()
        rust_system_deps += dep
    endif
endforeach

rust_generated_headers = []
foreach index : range(1, rust_headers.length() + 1)
    rust_generated_headers += rust_build[index]
endforeach

rust_dep = declare_dependency(
    sources: rust_generated_headers,
    include_directories: include_directories('.'),
    link_with: rust_build[0],
    dependencies: rust_system_deps,
)
