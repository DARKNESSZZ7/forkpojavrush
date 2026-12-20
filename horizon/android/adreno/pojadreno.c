// Opens Android's Vulkan loader through libadrenotools, so a custom Adreno driver (Turnip, for one)
// can stand in for the system's one. Only meant for Adreno GPUs on arm64: the app never calls this
// on another GPU, and a failure here just means the game goes on with the system driver.
//
// libadrenotools: BSD-2-Clause, Copyright (c) 2021 Billy Laws (https://github.com/bylaws/libadrenotools).
#include <dlfcn.h>
#include <stddef.h>

#include <adrenotools/driver.h>

/// Returns the `vkGetInstanceProcAddr` of a Vulkan loader that loads `driver_name` from `driver_dir`,
/// or NULL when that could not be set up. `hook_dir` is the app's nativeLibraryDir, where the hook
/// libraries sit; `tmp_dir` is a writable directory (needed on Android 9 and older).
void *pojadreno_open_vulkan(const char *hook_dir, const char *tmp_dir, const char *driver_dir,
                            const char *driver_name) {
    if (!hook_dir || !driver_dir || !driver_name)
        return NULL;
    void *handle = adrenotools_open_libvulkan(RTLD_NOW | RTLD_LOCAL, ADRENOTOOLS_DRIVER_CUSTOM,
                                              tmp_dir, hook_dir, driver_dir, driver_name, NULL, NULL);
    if (!handle)
        return NULL;
    return dlsym(handle, "vkGetInstanceProcAddr");
}
