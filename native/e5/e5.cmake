# native/e5/e5.cmake - basalt-e5: the target basalt's own program with native/e5/shim.cpp added, where the shim
# defines Basalt's run_session over the bridge and Rust's engine_core is linked in, so run_session drives e5_main.
# It takes the target basalt's SOURCES, INCLUDE_DIRECTORIES, COMPILE_DEFINITIONS, COMPILE_OPTIONS and
# LINK_LIBRARIES (a property the target does not carry comes NOTFOUND and is skipped), adds the shim's folder as
# include and the Rust static library, and ships the program to the same bin folder as basalt. EXCLUDE_FROM_ALL:
# only the name basalt-e5 builds it, never the default target.

get_filename_component(E5_REPO "${CMAKE_CURRENT_LIST_DIR}/../.." ABSOLUTE)
get_target_property(basalt_sources basalt SOURCES)
get_target_property(basalt_includes basalt INCLUDE_DIRECTORIES)
get_target_property(basalt_definitions basalt COMPILE_DEFINITIONS)
get_target_property(basalt_options basalt COMPILE_OPTIONS)
get_target_property(basalt_libraries basalt LINK_LIBRARIES)

add_executable(basalt-e5 EXCLUDE_FROM_ALL)

if(NOT basalt_sources STREQUAL "basalt_sources-NOTFOUND")
  target_sources(basalt-e5 PRIVATE ${basalt_sources})
endif()
target_sources(basalt-e5 PRIVATE ${E5_REPO}/native/e5/shim.cpp)

if(NOT basalt_includes STREQUAL "basalt_includes-NOTFOUND")
  target_include_directories(basalt-e5 PRIVATE ${basalt_includes})
endif()
target_include_directories(basalt-e5 PRIVATE ${E5_REPO}/native/e5)

if(NOT basalt_definitions STREQUAL "basalt_definitions-NOTFOUND")
  target_compile_definitions(basalt-e5 PRIVATE ${basalt_definitions})
endif()

if(NOT basalt_options STREQUAL "basalt_options-NOTFOUND")
  target_compile_options(basalt-e5 PRIVATE ${basalt_options})
endif()

if(NOT basalt_libraries STREQUAL "basalt_libraries-NOTFOUND")
  target_link_libraries(basalt-e5 PRIVATE ${basalt_libraries})
endif()
target_link_libraries(basalt-e5 PRIVATE ${E5_REPO}/target/release/libengine_core.a pthread dl m)

# The same bin folder basalt ships to (cmake/platform.cmake's basalt_ship_to_bin).
set_target_properties(basalt-e5 PROPERTIES RUNTIME_OUTPUT_DIRECTORY "$<1:${BASALT_BIN_DIR}>")