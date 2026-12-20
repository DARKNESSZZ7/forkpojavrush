cmake_minimum_required(VERSION 3.14)
# Builds libpojadreno.so and the hook libraries of libadrenotools (arm64-v8a only).
#   -DADRENOTOOLS_SRC=<a checkout of bylaws/libadrenotools with its submodules>
project(pojadreno LANGUAGES C CXX)

if(NOT ADRENOTOOLS_SRC)
    message(FATAL_ERROR "set ADRENOTOOLS_SRC to a libadrenotools checkout")
endif()

add_subdirectory(${ADRENOTOOLS_SRC} adrenotools)

add_library(pojadreno SHARED pojadreno.c)
target_link_libraries(pojadreno PRIVATE adrenotools log)
target_link_options(pojadreno PRIVATE "-Wl,--exclude-libs,ALL")
