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
#include <dirent.h>
#include <stdlib.h>
#include <string.h>
#include <stdio.h>
#include <sys/stat.h>
#include <fcntl.h>
#include <stdarg.h>
int open64(const char *path, int flags, ...) {
    int (*real_open)(const char *, int, ...) = dlsym(RTLD_NEXT, "open64");
    if (!(flags & O_CREAT) && (flags & O_TMPFILE) != O_TMPFILE)
        return real_open(path, flags);
    const char *root = getenv("PROJ_TEST_RENAME_ROOT");
    if (getenv("PROJ_TEST_FAIL_VERSION") && root && !strncmp(path, root, strlen(root)) &&
        !strncmp(path + strlen(root), "/.tmp", 5)) {
        FILE *description = fopen("DESCRIPTION", "r");
        char line[128];
        if (description && fgets(line, sizeof line, description) &&
            fgets(line, sizeof line, description) && !strcmp(line, "Version: 1.2.4\r\n"))
            fprintf(stderr, "denied VERSION after DESCRIPTION sync\n");
        if (description) fclose(description);
        errno = EIO;
        return -1;
    }
    va_list args;
    va_start(args, flags);
    mode_t mode = va_arg(args, mode_t);
    va_end(args);
    return real_open(path, flags, mode);
}
DIR *opendir(const char *path) {
    DIR *(*real_opendir)(const char *) = dlsym(RTLD_NEXT, "opendir");
    const char *watch = getenv("PROJ_TEST_COUNT_DIR");
    if (watch && !strcmp(path, watch))
        fprintf(stderr, "opened watched directory\n");
    return real_opendir(path);
}
int mkdir(const char *path, mode_t mode) {
    int (*real_mkdir)(const char *, mode_t) = dlsym(RTLD_NEXT, "mkdir");
    int result = real_mkdir(path, mode);
    const char *name = strrchr(path, '/');
    struct stat st;
    if (!result && getenv("PROJ_TEST_FAIL_RECORD") && name && strstr(name, "/.projr-get-") &&
        !stat(path, &st))
        fprintf(stderr, "created stage mode %o (requested %o)\n", st.st_mode & 0777, mode & 0777);
    return result;
}
static int ends(const char *text, const char *suffix) {
    size_t n = strlen(text), m = strlen(suffix);
    return n >= m && strcmp(text + n - m, suffix) == 0;
}
int unlinkat(int dir, const char *name, int flags) {
    if (getenv("PROJ_TEST_FAIL_CLEANUP") && !strcmp(name, "raw-data.json")) {
        fprintf(stderr, "failed old record removal\n");
        errno = EIO;
        return -1;
    }
    int (*real_unlinkat)(int, const char *, int) = dlsym(RTLD_NEXT, "unlinkat");
    return real_unlinkat(dir, name, flags);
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
    if (root && !strncmp(from, root, strlen(root)) && from[strlen(root)] == '/' &&
        getenv("PROJ_TEST_FAIL_PARENT") && strstr(from, "/.projr-get-") &&
        (ends(from, "/new/data.csv") || (strstr(from, "/aside-") && ends(to, "/input/private")))) {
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
    if (root && getenv("PROJ_TEST_FAIL_VERSION") && getenv("PROJ_TEST_FAIL_ROLLBACK") &&
        !strncmp(to, root, strlen(root)) && !strcmp(to + strlen(root), "/DESCRIPTION") &&
        ends(from, "/entry")) {
        errno = EIO;
        return -1;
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
