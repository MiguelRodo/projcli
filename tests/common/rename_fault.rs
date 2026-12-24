use std::{fs, path::Path, process::Command};

/// Interpose on filesystem calls in the fixture's child process only.
pub fn rename_fault(physical: &Path) -> std::path::PathBuf {
    let shim_source = physical.join("rename-fault.c");
    let shim = physical.join("rename-fault.so");
    fs::write(
        &shim_source,
        r#"
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <stdlib.h>
#include <string.h>
#include <stdio.h>
#include <sys/stat.h>
int mkdir(const char *path, mode_t mode) {
    int (*real_mkdir)(const char *, mode_t) = dlsym(RTLD_NEXT, "mkdir");
    int result = real_mkdir(path, mode);
    const char *name = strrchr(path, '/');
    struct stat st;
    if (!result && getenv("PROJ_TEST_FAIL_RECORD") && name && (strstr(name, "/.projr-get-") || strstr(name, "/projr-get-")) &&
        !stat(path, &st))
        fprintf(stderr, "created stage mode %o (requested %o)\n", st.st_mode & 0777, mode & 0777);
    return result;
}
static int ends(const char *text, const char *suffix) {
    size_t n = strlen(text), m = strlen(suffix);
    return n >= m && strcmp(text + n - m, suffix) == 0;
}
int rename(const char *from, const char *to) {
    const char *root = getenv("PROJ_TEST_RENAME_ROOT");
    if (root && strncmp(from, root, strlen(root)) == 0 &&
        from[strlen(root)] == '/' && strstr(from, "/.proj-download-") &&
        (ends(from, "/next") ||
         (getenv("PROJ_TEST_FAIL_ROLLBACK") && ends(from, "/previous")))) {
        errno = EIO;
        return -1;
    }
    /* proj restore/get: fail one label's install, optionally every rollback. */
    const char *label = getenv("PROJ_TEST_FAIL_NEW");
    if (root && strncmp(from, root, strlen(root)) == 0 && strstr(from, "/.projr-get-") &&
        ((label && strstr(from, label) && ends(from, "/new")) ||
         (getenv("PROJ_TEST_FAIL_ROLLBACK") && ends(from, "/original")))) {
        errno = EIO;
        return -1;
    }
    int (*real_rename)(const char *, const char *) = dlsym(RTLD_NEXT, "rename");
    if (getenv("PROJ_TEST_FAIL_RECORD") && root && !strncmp(from, root, strlen(root)) &&
        from[strlen(root)] == '/' && strstr(from, "/.projr/.projr-get-")) {
        if (ends(from, "/new/raw-data.json")) {
            fprintf(stderr, "failing raw-data install\n");
            errno = EIO;
            return -1;
        }
        int result = real_rename(from, to);
        if (!result && ends(from, "/new/raw-copy.json"))
            fprintf(stderr, "installed raw-copy\n");
        return result;
    }
    return real_rename(from, to);
}
"#,
    )
    .unwrap();
    let compiled = Command::new("cc")
        .args(["-shared", "-fPIC"])
        .arg(&shim_source)
        .args(["-ldl", "-o"])
        .arg(&shim)
        .output()
        .unwrap();
    assert!(
        compiled.status.success(),
        "{}",
        String::from_utf8_lossy(&compiled.stderr)
    );
    shim
}
