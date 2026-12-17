cmake_minimum_required(VERSION 3.16)

if(NOT DEFINED CMAKE_TOOLCHAIN_FILE)
  if(DEFINED ENV{VITASDK})
    set(CMAKE_TOOLCHAIN_FILE "$ENV{VITASDK}/share/vita.toolchain.cmake" CACHE PATH "toolchain file")
  else()
    message(FATAL_ERROR "Please define VITASDK to point to your SDK path!")
  endif()
endif()

project(horizon_depth_tool C)
include("${VITASDK}/share/vita.cmake" REQUIRED)

# psvDebugScreen from the VitaSDK samples (github.com/vitasdk/samples, common/).
set(DEBUGSCREEN_DIR "$ENV{HOME}/vita-tools/samples/common" CACHE PATH "VitaSDK samples' common folder")

set(VITA_APP_NAME "Horizon depth tool")
set(VITA_TITLEID  "HZNV00010")
set(VITA_VERSION  "01.00")

# vita_create_self's CONFIG leaks into later calls (vita.cmake is a macro), so the app comes first.
# The app that measures the limit and loads the kernel module.
add_executable(depth_tool app/main.c ${DEBUGSCREEN_DIR}/debugScreen.c)
target_include_directories(depth_tool PRIVATE ${DEBUGSCREEN_DIR})
target_compile_options(depth_tool PRIVATE -Wall -O2 -std=gnu11)
target_link_libraries(depth_tool
  taihen_stub
  SceDisplay_stub
  SceCtrl_stub
  SceKernelModulemgr_stub
)
vita_create_self(depth_tool.self depth_tool UNSAFE)
# Kernel module: firmware 3.63 to 3.74 (SceModulemgrForKernel_363: those firmwares' NIDs; 3.60 has others).
add_executable(depth_dump kernel/dump.c)
target_compile_options(depth_dump PRIVATE -Wall -O2 -fno-builtin)
target_link_libraries(depth_dump
  taihenForKernel_stub
  SceModulemgrForKernel_363_stub
  SceIofilemgrForDriver_stub
  SceSysclibForDriver_stub
)
set_target_properties(depth_dump PROPERTIES LINK_FLAGS "-nostdlib -Wl,-q")
vita_create_self(depth_dump.skprx depth_dump CONFIG ${CMAKE_SOURCE_DIR}/kernel/exports.yml UNSAFE)

vita_create_vpk(horizon-depth-tool.vpk ${VITA_TITLEID} depth_tool.self
  VERSION ${VITA_VERSION}
  NAME ${VITA_APP_NAME}
  FILE ${CMAKE_CURRENT_BINARY_DIR}/depth_dump.skprx depth_dump.skprx
)
add_dependencies(horizon-depth-tool.vpk-vpk depth_dump.skprx-self)
