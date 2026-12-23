# E5a — map of the seam between Basalt's scheduler and its model code

The seam is the class ModelSession (with LoadedModel and ModelAdapter in the same
file) in Basalt's include/basalt/model/adapter.hpp: the scheduler in
src/program/serve calls it, and the model code (qwen4exp, BatchSession) implements
it. The "Used seam" section is the list the Rust side must be able to call.
Made again with: `python3 tools/e5_seam.py scratch/e5/basalt-src` (B is read-only;
Python standard library only; no GPU). Basalt version: 0.9.0 (CMakeLists.txt:13).
Known limit: names are matched as text, so a method with the same name in another
class can add a false call site (or a false override).

# E5a: the seam between Basalt's scheduler and its model code

Built by `tools/e5_seam.py` from Basalt 0.9.0 (`/home/jkzero/dsh-rs/scratch/e5/basalt-src`), read-only.

## Methods

### ModelSession

| method | line | pure | BatchSession | qwen4exp | serve call sites |
|---|---|---|---|---|---|
| decode_window | include/basalt/model/adapter.hpp:191 | yes | - | src/models/qwen4exp/serve/session.hpp:23 | src/program/serve/batch_round.cpp:545, src/program/serve/batch_round.cpp:681, src/program/serve/session_request.cpp:125, src/program/serve/session_request_read.cpp:524 |
| prefill_chunk | include/basalt/model/adapter.hpp:192 | yes | - | src/models/qwen4exp/serve/session.hpp:24 | src/program/serve/session_request_read.cpp:249, src/program/serve/session_request_read.cpp:318, src/program/serve/session_request_read.cpp:405 |
| prefill_window_rows | include/basalt/model/adapter.hpp:196 | no | - | src/models/qwen4exp/serve/session.hpp:27 | src/program/serve/session_request_read.cpp:117, src/program/serve/session_request_read.cpp:271 |
| prefill_alone_rows | include/basalt/model/adapter.hpp:200 | no | - | src/models/qwen4exp/serve/session.hpp:29 | src/program/serve/session_request_read.cpp:269, src/program/serve/session_request_read.cpp:334 |
| prefill_alone_min_rows | include/basalt/model/adapter.hpp:203 | no | - | src/models/qwen4exp/serve/session.hpp:31 | src/program/serve/session_request_read.cpp:272 |
| prefill_beside_rows | include/basalt/model/adapter.hpp:206 | no | - | src/models/qwen4exp/serve/session.hpp:32 | src/program/serve/session_request_read.cpp:118, src/program/serve/session_request_read.cpp:272 |
| prefill_between_min_rows | include/basalt/model/adapter.hpp:209 | no | - | src/models/qwen4exp/serve/session.hpp:33 | src/program/serve/session_request_read.cpp:118, src/program/serve/session_request_read.cpp:188 |
| prefill_yieldable | include/basalt/model/adapter.hpp:211 | no | - | - | src/program/serve/session_engine.cpp:114, src/program/serve/session_request_read.cpp:114, src/program/serve/session_request_read.cpp:149 |
| prefill_mixed_images | include/basalt/model/adapter.hpp:213 | no | - | src/models/qwen4exp/serve/session.hpp:37 | src/program/serve/session_request_read.cpp:183 |
| prefill_mixed_chunk_rows | include/basalt/model/adapter.hpp:215 | no | - | src/models/qwen4exp/serve/session.hpp:38 | src/program/serve/session_request_read.cpp:184, src/program/serve/session_request_read.cpp:185 |
| batch_rows | include/basalt/model/adapter.hpp:217 | no | - | src/models/qwen4exp/serve/session.hpp:41 | src/program/serve/batch_round.cpp:405, src/program/serve/batch_round.cpp:498 |
| batch_capacity | include/basalt/model/adapter.hpp:220 | no | - | src/models/qwen4exp/serve/session.hpp:42 | - |
| round_rows | include/basalt/model/adapter.hpp:224 | no | - | src/models/qwen4exp/serve/session.hpp:43 | src/program/serve/batch_round.cpp:581, src/program/serve/batch_round.cpp:623, src/program/serve/batch_round.cpp:731 |
| window_rows_class | include/basalt/model/adapter.hpp:231 | no | - | src/models/qwen4exp/serve/session.hpp:44 | src/program/serve/batch_round.cpp:632 |
| timed_windows | include/basalt/model/adapter.hpp:234 | no | - | src/models/qwen4exp/serve/session.hpp:45 | src/program/serve/session_engine.cpp:15, src/program/serve/session_engine.cpp:16 |
| measured_rounds | include/basalt/model/adapter.hpp:240 | no | - | src/models/qwen4exp/serve/session.hpp:46 | src/program/serve/batch_round.cpp:242, src/program/serve/batch_round.cpp:571 |
| full_draft_windows | include/basalt/model/adapter.hpp:243 | no | - | src/models/qwen4exp/serve/session.hpp:47 | src/program/serve/batch_round.cpp:241, src/program/serve/batch_round.cpp:272, src/program/serve/batch_round.cpp:441, src/program/serve/batch_round.cpp:580, src/program/serve/batch_round.cpp:656 |
| routed_experts | include/basalt/model/adapter.hpp:245 | no | - | src/models/qwen4exp/serve/session.hpp:48 | src/program/serve/batch_round.cpp:242, src/program/serve/batch_round.cpp:574 |
| decode_batch | include/basalt/model/adapter.hpp:249 | no | include/basalt/model/batch_driver.hpp:68 | - | src/program/serve/batch_round.cpp:686 |
| split_pipeline_capable | include/basalt/model/adapter.hpp:257 | no | include/basalt/model/batch_driver.hpp:200 | - | src/program/serve/batch_round.cpp:240, src/program/serve/batch_round.cpp:403, src/program/serve/batch_round.cpp:493 |
| split_pipeline_draft_on_stage1 | include/basalt/model/adapter.hpp:260 | no | - | - | src/program/serve/batch_round.cpp:426, src/program/serve/batch_round.cpp:456, src/program/serve/batch_round.cpp:517, src/program/serve/batch_round.cpp:607 |
| split_pipeline_overlap_check | include/basalt/model/adapter.hpp:263 | no | - | src/models/qwen4exp/serve/session.hpp:69 | - |
| decode_batch_stage0 | include/basalt/model/adapter.hpp:266 | no | include/basalt/model/batch_driver.hpp:202 | - | src/program/serve/batch_round.cpp:421, src/program/serve/batch_round.cpp:451, src/program/serve/batch_round.cpp:509, src/program/serve/batch_round.cpp:512, src/program/serve/batch_round.cpp:597, src/program/serve/batch_round.cpp:602 |
| decode_batch_stage1 | include/basalt/model/adapter.hpp:273 | no | include/basalt/model/batch_driver.hpp:246 | - | src/program/serve/batch_round.cpp:97 |
| set_split_pipeline_overlap | include/basalt/model/adapter.hpp:279 | no | - | - | src/program/serve/batch_round.cpp:374, src/program/serve/batch_round.cpp:377 |
| round_begin | include/basalt/model/adapter.hpp:282 | no | - | src/models/qwen4exp/serve/session.hpp:49 | src/program/serve/batch_round.cpp:528, src/program/serve/batch_round.cpp:563, src/program/serve/session_runtime.hpp:194 |
| decode_kept | include/basalt/model/adapter.hpp:290 | no | - | src/models/qwen4exp/serve/session.hpp:50 | src/program/serve/batch_round.cpp:194, src/program/serve/batch_round.cpp:366, src/program/serve/batch_round.cpp:753, src/program/serve/session_request.cpp:162, src/program/serve/session_request_read.cpp:527, src/program/serve/slot_window.cpp:123 |
| prepare | include/basalt/model/adapter.hpp:295 | no | - | src/models/qwen4exp/serve/session.hpp:39 | src/program/serve/session_engine.cpp:105 |
| between_requests | include/basalt/model/adapter.hpp:297 | no | - | src/models/qwen4exp/serve/session.hpp:40 | src/program/serve/commands.cpp:200, src/program/serve/commands.cpp:205, src/program/serve/commands.cpp:389 |
| end_prompt | include/basalt/model/adapter.hpp:299 | no | - | src/models/qwen4exp/serve/session.hpp:25 | src/program/serve/session_request.cpp:280, src/program/serve/session_request_read.cpp:347, src/program/serve/session_request_read.cpp:477 |
| admissions_follow | include/basalt/model/adapter.hpp:301 | no | - | src/models/qwen4exp/serve/session.hpp:26 | src/program/serve/session_request.cpp:279, src/program/serve/session_request.cpp:281 |
| set_logit_bias | include/basalt/model/adapter.hpp:303 | no | - | src/models/qwen4exp/serve/session.hpp:64 | src/program/serve/session_request.cpp:228 |
| set_control_vector | include/basalt/model/adapter.hpp:306 | no | - | src/models/qwen4exp/serve/session.hpp:66 | src/program/serve/session_runtime.hpp:330 |
| slot_logit_bias | include/basalt/model/adapter.hpp:308 | no | - | src/models/qwen4exp/serve/session.hpp:68 | src/program/serve/request_parse.cpp:194, src/program/serve/session_runtime.hpp:98 |
| resample_row | include/basalt/model/adapter.hpp:312 | no | - | src/models/qwen4exp/serve/session.hpp:63 | src/program/serve/decode_loop.hpp:152, src/program/serve/decode_loop.hpp:192, src/program/serve/session_request.cpp:142, src/program/serve/slot_window.cpp:183, src/program/serve/slot_window.cpp:229 |
| max_window | include/basalt/model/adapter.hpp:314 | no | - | src/models/qwen4exp/serve/session.hpp:51 | src/program/serve/batch_round.cpp:240, src/program/serve/batch_round.cpp:258, src/program/serve/batch_round.cpp:732, src/program/serve/batch_round.cpp:749, src/program/serve/decode_loop.hpp:30, src/program/serve/decode_loop.hpp:30 +15 |
| max_verify_window | include/basalt/model/adapter.hpp:317 | no | - | - | src/program/serve/decode_loop.hpp:30, src/program/serve/session_runtime.hpp:207 |
| window_cold | include/basalt/model/adapter.hpp:319 | no | - | - | src/program/serve/batch_round.cpp:707, src/program/serve/decode_loop.hpp:318, src/program/serve/session_request.cpp:184, src/program/serve/session_runtime.hpp:311, src/program/serve/slot_window.cpp:403, src/program/serve/slot_window.cpp:447 |
| window_parts | include/basalt/model/adapter.hpp:322 | no | - | src/models/qwen4exp/serve/session.hpp:67 | src/program/serve/batch_round.cpp:538, src/program/serve/batch_round.cpp:548, src/program/serve/batch_round.cpp:670, src/program/serve/batch_round.cpp:690, src/program/serve/decode_loop.hpp:119, src/program/serve/decode_loop.hpp:127 +1 |
| window_capture_ms | include/basalt/model/adapter.hpp:325 | no | - | - | src/program/serve/batch_round.cpp:708, src/program/serve/session_request.cpp:184, src/program/serve/slot_window.cpp:447 |
| decode_adapt_stats | include/basalt/model/adapter.hpp:327 | no | - | src/models/qwen4exp/serve/session.hpp:65 | src/program/serve/request_finish.cpp:179, src/program/serve/session_request.cpp:21, src/program/serve/session_request_read.cpp:492, src/program/serve/slot_window.cpp:495 |
| prompt_fold_window | include/basalt/model/adapter.hpp:328 | no | - | src/models/qwen4exp/serve/session.hpp:52 | src/program/serve/session_request.cpp:100, src/program/serve/session_request_read.cpp:130 |
| prompt_fold_turn_limit | include/basalt/model/adapter.hpp:330 | no | - | src/models/qwen4exp/serve/session.hpp:53 | src/program/serve/session_request_read.cpp:134 |
| window_limit | include/basalt/model/adapter.hpp:333 | no | - | - | src/program/serve/session_request.cpp:40, src/program/serve/slot_window.cpp:45 |
| own_window | include/basalt/model/adapter.hpp:337 | no | - | src/models/qwen4exp/serve/session.hpp:54 | src/program/serve/batch_round.cpp:284, src/program/serve/slot_window.cpp:48 |
| copy_drafts | include/basalt/model/adapter.hpp:342 | no | - | src/models/qwen4exp/serve/session.hpp:55 | src/program/serve/session_runtime.hpp:167, src/program/serve/session_runtime.hpp:216, src/program/serve/slot_window.cpp:89 |
| draft_begin | include/basalt/model/adapter.hpp:345 | no | - | src/models/qwen4exp/serve/session.hpp:56 | src/program/serve/session_runtime.hpp:273, src/program/serve/slot_window.cpp:130 |
| set_draft_launch_hook | include/basalt/model/adapter.hpp:349 | no | - | src/models/qwen4exp/serve/session.hpp:57 | src/program/serve/session_runtime.hpp:272, src/program/serve/session_runtime.hpp:274 |
| draft_batch | include/basalt/model/adapter.hpp:352 | no | - | src/models/qwen4exp/serve/session.hpp:58 | src/program/serve/batch_round.cpp:200, src/program/serve/batch_round.cpp:376, src/program/serve/batch_round.cpp:764 |
| draft_end | include/basalt/model/adapter.hpp:363 | no | - | src/models/qwen4exp/serve/session.hpp:60 | src/program/serve/session_runtime.hpp:285, src/program/serve/slot_window.cpp:420 |
| row_logprobs | include/basalt/model/adapter.hpp:366 | no | - | src/models/qwen4exp/serve/session.hpp:61 | src/program/serve/decode_loop.hpp:226, src/program/serve/session_runtime.hpp:235, src/program/serve/slot_window.cpp:270 |
| copy_logits | include/basalt/model/adapter.hpp:368 | no | - | src/models/qwen4exp/serve/session.hpp:62 | src/program/serve/decode_loop.hpp:196, src/program/serve/decode_loop.hpp:238, src/program/serve/session_runtime.hpp:233, src/program/serve/slot_window.cpp:235 |
| set_low_memory | include/basalt/model/adapter.hpp:372 | no | - | src/models/qwen4exp/serve/session.hpp:118 | src/program/serve/session_engine.cpp:176 |
| set_vram_reserve | include/basalt/model/adapter.hpp:375 | no | - | src/models/qwen4exp/serve/session.hpp:119 | src/program/serve/session_engine.cpp:167 |
| running_bytes | include/basalt/model/adapter.hpp:381 | no | - | src/models/qwen4exp/serve/session.hpp:82 | src/program/serve/session_park.cpp:22, src/program/serve/session_park.cpp:119, src/program/serve/session_pool.cpp:40, src/program/serve/session_pool.cpp:152, src/program/serve/session_runtime.hpp:121, src/program/serve/session_write.cpp:201 +3 |
| running_state | include/basalt/model/adapter.hpp:382 | no | - | src/models/qwen4exp/serve/session.hpp:83 | src/program/serve/runtime.cpp:449, src/program/serve/session_pool.cpp:10, src/program/serve/session_pool.cpp:87, src/program/serve/session_swap.cpp:15, src/program/serve/session_swap.cpp:68, src/program/serve/session_write.cpp:458 +1 |
| running_restored | include/basalt/model/adapter.hpp:385 | no | - | src/models/qwen4exp/serve/session.hpp:84 | src/program/serve/session_pool.cpp:32, src/program/serve/session_swap.cpp:71 |
| cells_bytes | include/basalt/model/adapter.hpp:389 | no | - | src/models/qwen4exp/serve/session.hpp:85 | src/program/serve/session_park.cpp:22, src/program/serve/session_park.cpp:119, src/program/serve/session_pool.cpp:152, src/program/serve/session_runtime.hpp:121, src/program/serve/session_write.cpp:252 |
| cells_capture_bytes | include/basalt/model/adapter.hpp:390 | no | - | src/models/qwen4exp/serve/session.hpp:87 | src/program/serve/session_write.cpp:249 |
| save_cells | include/basalt/model/adapter.hpp:393 | no | - | src/models/qwen4exp/serve/session.hpp:88 | src/program/serve/session_swap.cpp:16, src/program/serve/session_write.cpp:55 |
| park_cells_bytes | include/basalt/model/adapter.hpp:395 | no | - | src/models/qwen4exp/serve/session.hpp:89 | src/program/serve/runtime.cpp:118, src/program/serve/session_write.cpp:357 |
| park_prefault_sizes | include/basalt/model/adapter.hpp:399 | no | - | src/models/qwen4exp/serve/session.hpp:90 | src/program/serve/runtime.cpp:135, src/program/serve/runtime.cpp:213 |
| save_park_cells | include/basalt/model/adapter.hpp:400 | no | - | src/models/qwen4exp/serve/session.hpp:91 | src/program/serve/session_write.cpp:53 |
| reuses_restored_cells | include/basalt/model/adapter.hpp:403 | no | - | src/models/qwen4exp/serve/session.hpp:86 | src/program/serve/session_request.cpp:271 |
| save_reusing_cells | include/basalt/model/adapter.hpp:405 | no | - | src/models/qwen4exp/serve/session.hpp:93 | src/program/serve/session_write.cpp:54 |
| restore_cells | include/basalt/model/adapter.hpp:410 | no | - | src/models/qwen4exp/serve/session.hpp:95 | src/program/serve/session_request.cpp:254, src/program/serve/session_swap.cpp:66 |
| copies_cells | include/basalt/model/adapter.hpp:413 | no | - | src/models/qwen4exp/serve/session.hpp:96 | src/program/serve/session_runtime.hpp:131 |
| can_copy_cells_from | include/basalt/model/adapter.hpp:415 | no | - | src/models/qwen4exp/serve/session.hpp:99 | src/program/serve/session_runtime.hpp:133 |
| copy_cells_from | include/basalt/model/adapter.hpp:416 | no | - | src/models/qwen4exp/serve/session.hpp:100 | src/program/serve/session_write.cpp:422 |
| idle_copy_limit | include/basalt/model/adapter.hpp:418 | no | - | src/models/qwen4exp/serve/session.hpp:97 | src/program/serve/request_restore.cpp:404, src/program/serve/session_runtime.hpp:130 |
| copy_idle_end | include/basalt/model/adapter.hpp:419 | no | - | src/models/qwen4exp/serve/session.hpp:98 | src/program/serve/session_write.cpp:417 |
| streams_cells | include/basalt/model/adapter.hpp:423 | no | - | src/models/qwen4exp/serve/session.hpp:101 | src/program/serve/session_park.cpp:25, src/program/serve/session_park.cpp:184, src/program/serve/session_park.cpp:187, src/program/serve/session_pool.cpp:202, src/program/serve/session_runtime.hpp:339, src/program/serve/session_write.cpp:270 |
| cells_source | include/basalt/model/adapter.hpp:427 | no | - | src/models/qwen4exp/serve/session.hpp:102 | src/program/serve/session_write.cpp:112 |
| restore_cells_read | include/basalt/model/adapter.hpp:430 | no | - | src/models/qwen4exp/serve/session.hpp:103 | src/program/serve/session_request.cpp:253 |
| set_history | include/basalt/model/adapter.hpp:432 | no | - | src/models/qwen4exp/serve/session.hpp:106 | src/program/serve/session_request.cpp:256, src/program/serve/session_swap.cpp:72 |
| disk_min_tokens | include/basalt/model/adapter.hpp:434 | no | - | - | src/program/serve/session_runtime.hpp:87 |
| disk_row_cells | include/basalt/model/adapter.hpp:436 | no | - | src/models/qwen4exp/serve/session.hpp:105 | src/program/serve/session_engine.cpp:36 |
| expert_counts | include/basalt/model/adapter.hpp:441 | no | - | src/models/qwen4exp/serve/session.hpp:120 | src/program/serve/session_park.cpp:282, src/program/serve/session_request.cpp:23, src/program/serve/session_request.cpp:286 |
| experts_by_card | include/basalt/model/adapter.hpp:444 | no | - | src/models/qwen4exp/serve/session.hpp:121 | src/program/serve/session_park.cpp:256, src/program/serve/session_write.cpp:14 |
| off_card_expert_share | include/basalt/model/adapter.hpp:446 | no | - | - | src/program/serve/session_engine.cpp:14 |
| kv_by_card | include/basalt/model/adapter.hpp:450 | no | - | src/models/qwen4exp/serve/session.hpp:75 | src/program/serve/session_write.cpp:20 |
| kv_unmapped_by_card | include/basalt/model/adapter.hpp:453 | no | - | src/models/qwen4exp/serve/session.hpp:76 | src/program/serve/session_write.cpp:21 |
| expert_map | include/basalt/model/adapter.hpp:456 | no | - | src/models/qwen4exp/serve/session.hpp:122 | src/program/serve/session_runtime.hpp:101 |
| weight_map | include/basalt/model/adapter.hpp:462 | no | - | - | src/program/serve/session_runtime.hpp:104 |
| info_words | include/basalt/model/adapter.hpp:467 | no | - | src/models/qwen4exp/serve/session.hpp:123 | src/program/serve/session_engine.cpp:113 |
| kv_back | include/basalt/model/adapter.hpp:471 | no | - | src/models/qwen4exp/serve/session.hpp:72 | src/program/serve/session_pool.cpp:260, src/program/serve/session_pool.cpp:274 |
| kv_trim | include/basalt/model/adapter.hpp:473 | no | - | src/models/qwen4exp/serve/session.hpp:73 | src/program/serve/session_pool.cpp:230, src/program/serve/session_request.cpp:215, src/program/serve/session_swap.cpp:28, src/program/serve/slot_window.cpp:539 |
| kv_pool_line | include/basalt/model/adapter.hpp:475 | no | - | src/models/qwen4exp/serve/session.hpp:74 | src/program/serve/session_engine.cpp:125, src/program/serve/session_pool.cpp:226, src/program/serve/session_pool.cpp:247, src/program/serve/session_pool.cpp:267, src/program/serve/session_pool.cpp:308, src/program/serve/session_pool.cpp:335 +2 |
| kv_room_wanted | include/basalt/model/adapter.hpp:480 | no | - | src/models/qwen4exp/serve/session.hpp:77 | src/program/serve/session_pool.cpp:299 |
| prompt_room_wanted | include/basalt/model/adapter.hpp:484 | no | - | src/models/qwen4exp/serve/session.hpp:78 | src/program/serve/session_pool.cpp:319, src/program/serve/session_pool.cpp:331 |
| kv_room_take | include/basalt/model/adapter.hpp:486 | no | - | src/models/qwen4exp/serve/session.hpp:79 | src/program/serve/session_pool.cpp:261, src/program/serve/session_request.cpp:216 |
| kv_ceiling | include/basalt/model/adapter.hpp:489 | no | - | src/models/qwen4exp/serve/session.hpp:80 | src/program/serve/session_park.cpp:235, src/program/serve/session_park.cpp:274 |
| kv_above_base | include/basalt/model/adapter.hpp:491 | no | - | - | src/program/serve/session_park.cpp:74 |
| trim_kv | include/basalt/model/adapter.hpp:494 | no | - | - | src/program/serve/session_park.cpp:217, src/program/serve/session_request.cpp:212 |
| take_vram_line | include/basalt/model/adapter.hpp:497 | no | - | src/models/qwen4exp/serve/session.hpp:81 | src/program/serve/session_pool.cpp:380 |
| encode_image | include/basalt/model/adapter.hpp:500 | no | - | src/models/qwen4exp/serve/session.hpp:111 | src/program/serve/session_swap.cpp:291 |
| encode_patches | include/basalt/model/adapter.hpp:507 | no | - | src/models/qwen4exp/serve/session.hpp:113 | src/program/serve/session_swap.cpp:249 |
| reads_patches | include/basalt/model/adapter.hpp:511 | no | - | src/models/qwen4exp/serve/session.hpp:109 | src/program/serve/session_engine.cpp:112, src/program/serve/session_swap.cpp:232 |
| images_begin | include/basalt/model/adapter.hpp:515 | no | - | src/models/qwen4exp/serve/session.hpp:110 | src/program/serve/session_swap.cpp:218 |
| images_done | include/basalt/model/adapter.hpp:517 | no | - | src/models/qwen4exp/serve/session.hpp:114 | src/program/serve/session_swap.cpp:313 |
| prefill_embeddings | include/basalt/model/adapter.hpp:520 | no | - | src/models/qwen4exp/serve/session.hpp:115 | src/program/serve/session_request_read.cpp:256 |

### LoadedModel

| method | line | pure | BatchSession | qwen4exp | serve call sites |
|---|---|---|---|---|---|
| desc | include/basalt/model/adapter.hpp:531 | yes | - | src/models/qwen4exp/serve/serve.cpp:26 | src/program/serve/session_engine.cpp:31, src/program/serve/session_request_read.cpp:57, src/program/serve/session_runtime.hpp:54, src/program/serve/session_runtime.hpp:162 |
| context | include/basalt/model/adapter.hpp:533 | no | - | - | - |
| plan | include/basalt/model/adapter.hpp:538 | yes | - | src/models/qwen4exp/serve/serve.cpp:27 | - |
| attach | include/basalt/model/adapter.hpp:541 | yes | - | src/models/qwen4exp/serve/serve.cpp:31 | - |
| peer | include/basalt/model/adapter.hpp:543 | no | - | - | - |
| gpu_report | include/basalt/model/adapter.hpp:546 | no | - | - | - |

### ModelAdapter

| method | line | pure | BatchSession | qwen4exp | serve call sites |
|---|---|---|---|---|---|
| arch | include/basalt/model/adapter.hpp:578 | yes | - | src/models/qwen4exp/adapter.cpp:30 | - |
| validate | include/basalt/model/adapter.hpp:580 | yes | - | src/models/qwen4exp/adapter.cpp:32 | - |
| describe | include/basalt/model/adapter.hpp:582 | yes | - | src/models/qwen4exp/adapter.cpp:34 | src/program/serve/batch_round.cpp:652, src/program/serve/batch_round.cpp:652, src/program/serve/batch_round.cpp:654 |
| make_model | include/basalt/model/adapter.hpp:584 | no | - | - | - |
| shipped_profiles | include/basalt/model/adapter.hpp:590 | no | - | - | - |
| side_tables | include/basalt/model/adapter.hpp:591 | no | - | src/models/qwen4exp/adapter.cpp:72 | - |
| tokenizer_spec | include/basalt/model/adapter.hpp:592 | yes | - | src/models/qwen4exp/adapter.cpp:76 | - |
| run | include/basalt/model/adapter.hpp:594 | no | - | src/models/qwen4exp/adapter.cpp:36 | - |
| kv_formats | include/basalt/model/adapter.hpp:600 | no | - | src/models/qwen4exp/adapter.cpp:40 | - |
| planned_spec | include/basalt/model/adapter.hpp:602 | no | - | src/models/qwen4exp/adapter.cpp:94 | - |
| quality_flags | include/basalt/model/adapter.hpp:604 | no | - | src/models/qwen4exp/adapter.cpp:68 | - |
| quality_window | include/basalt/model/adapter.hpp:606 | no | - | src/models/qwen4exp/adapter.cpp:69 | - |
| max_slots | include/basalt/model/adapter.hpp:609 | yes | - | src/models/qwen4exp/adapter.cpp:44 | - |
| pooled_slots | include/basalt/model/adapter.hpp:614 | no | - | src/models/qwen4exp/adapter.cpp:49 | - |
| reads_beside | include/basalt/model/adapter.hpp:622 | no | - | src/models/qwen4exp/adapter.cpp:57 | - |
| blas_own_workspaces | include/basalt/model/adapter.hpp:629 | no | - | src/models/qwen4exp/adapter.cpp:59 | - |
| kernel_stack_limit_bytes | include/basalt/model/adapter.hpp:631 | no | - | src/models/qwen4exp/adapter.cpp:61 | - |
| gpu_modes | include/basalt/model/adapter.hpp:633 | yes | - | src/models/qwen4exp/adapter.cpp:65 | - |
| token_names | include/basalt/model/adapter.hpp:634 | yes | - | src/models/qwen4exp/adapter.cpp:84 | - |
| pretokenizer | include/basalt/model/adapter.hpp:645 | yes | - | src/models/qwen4exp/adapter.cpp:78 | src/program/serve/session_engine.cpp:189 |
| pretokenizers | include/basalt/model/adapter.hpp:647 | no | - | src/models/qwen4exp/adapter.cpp:80 | src/program/serve/session_engine.cpp:190 |
| tool_form | include/basalt/model/adapter.hpp:648 | yes | - | src/models/qwen4exp/adapter.cpp:86 | - |
| tool_form | include/basalt/model/adapter.hpp:650 | no | - | src/models/qwen4exp/adapter.cpp:86 | - |
| reply_form | include/basalt/model/adapter.hpp:652 | no | - | - | - |
| reply_form | include/basalt/model/adapter.hpp:654 | no | - | - | - |
| make_options | include/basalt/model/adapter.hpp:656 | no | - | src/models/qwen4exp/adapter.cpp:88 | - |
| apply_flag | include/basalt/model/adapter.hpp:660 | no | - | src/models/qwen4exp/adapter.cpp:89 | - |
| finish_flags | include/basalt/model/adapter.hpp:665 | no | - | src/models/qwen4exp/adapter.cpp:103 | - |
| plan_memory | include/basalt/model/adapter.hpp:669 | no | - | src/models/qwen4exp/adapter.cpp:42 | - |

## Used seam

ModelSession methods with at least one call site in src/program/serve and an override in
qwen4exp or BatchSession; sorted by number of call sites. This is the list the
Rust side must be able to call.

| method | call sites | BatchSession | qwen4exp |
|---|---|---|---|
| max_window | 21 | - | src/models/qwen4exp/serve/session.hpp:51 |
| running_bytes | 9 | - | src/models/qwen4exp/serve/session.hpp:82 |
| kv_pool_line | 8 | - | src/models/qwen4exp/serve/session.hpp:74 |
| window_parts | 7 | - | src/models/qwen4exp/serve/session.hpp:67 |
| running_state | 7 | - | src/models/qwen4exp/serve/session.hpp:83 |
| decode_batch_stage0 | 6 | include/basalt/model/batch_driver.hpp:202 | - |
| decode_kept | 6 | - | src/models/qwen4exp/serve/session.hpp:50 |
| streams_cells | 6 | - | src/models/qwen4exp/serve/session.hpp:101 |
| full_draft_windows | 5 | - | src/models/qwen4exp/serve/session.hpp:47 |
| resample_row | 5 | - | src/models/qwen4exp/serve/session.hpp:63 |
| cells_bytes | 5 | - | src/models/qwen4exp/serve/session.hpp:85 |
| decode_window | 4 | - | src/models/qwen4exp/serve/session.hpp:23 |
| decode_adapt_stats | 4 | - | src/models/qwen4exp/serve/session.hpp:65 |
| copy_logits | 4 | - | src/models/qwen4exp/serve/session.hpp:62 |
| kv_trim | 4 | - | src/models/qwen4exp/serve/session.hpp:73 |
| prefill_chunk | 3 | - | src/models/qwen4exp/serve/session.hpp:24 |
| round_rows | 3 | - | src/models/qwen4exp/serve/session.hpp:43 |
| split_pipeline_capable | 3 | include/basalt/model/batch_driver.hpp:200 | - |
| round_begin | 3 | - | src/models/qwen4exp/serve/session.hpp:49 |
| between_requests | 3 | - | src/models/qwen4exp/serve/session.hpp:40 |
| end_prompt | 3 | - | src/models/qwen4exp/serve/session.hpp:25 |
| copy_drafts | 3 | - | src/models/qwen4exp/serve/session.hpp:55 |
| draft_batch | 3 | - | src/models/qwen4exp/serve/session.hpp:58 |
| row_logprobs | 3 | - | src/models/qwen4exp/serve/session.hpp:61 |
| expert_counts | 3 | - | src/models/qwen4exp/serve/session.hpp:120 |
| prefill_window_rows | 2 | - | src/models/qwen4exp/serve/session.hpp:27 |
| prefill_alone_rows | 2 | - | src/models/qwen4exp/serve/session.hpp:29 |
| prefill_beside_rows | 2 | - | src/models/qwen4exp/serve/session.hpp:32 |
| prefill_between_min_rows | 2 | - | src/models/qwen4exp/serve/session.hpp:33 |
| prefill_mixed_chunk_rows | 2 | - | src/models/qwen4exp/serve/session.hpp:38 |
| batch_rows | 2 | - | src/models/qwen4exp/serve/session.hpp:41 |
| timed_windows | 2 | - | src/models/qwen4exp/serve/session.hpp:45 |
| measured_rounds | 2 | - | src/models/qwen4exp/serve/session.hpp:46 |
| routed_experts | 2 | - | src/models/qwen4exp/serve/session.hpp:48 |
| admissions_follow | 2 | - | src/models/qwen4exp/serve/session.hpp:26 |
| slot_logit_bias | 2 | - | src/models/qwen4exp/serve/session.hpp:68 |
| prompt_fold_window | 2 | - | src/models/qwen4exp/serve/session.hpp:52 |
| own_window | 2 | - | src/models/qwen4exp/serve/session.hpp:54 |
| draft_begin | 2 | - | src/models/qwen4exp/serve/session.hpp:56 |
| set_draft_launch_hook | 2 | - | src/models/qwen4exp/serve/session.hpp:57 |
| draft_end | 2 | - | src/models/qwen4exp/serve/session.hpp:60 |
| running_restored | 2 | - | src/models/qwen4exp/serve/session.hpp:84 |
| save_cells | 2 | - | src/models/qwen4exp/serve/session.hpp:88 |
| park_cells_bytes | 2 | - | src/models/qwen4exp/serve/session.hpp:89 |
| park_prefault_sizes | 2 | - | src/models/qwen4exp/serve/session.hpp:90 |
| restore_cells | 2 | - | src/models/qwen4exp/serve/session.hpp:95 |
| idle_copy_limit | 2 | - | src/models/qwen4exp/serve/session.hpp:97 |
| set_history | 2 | - | src/models/qwen4exp/serve/session.hpp:106 |
| experts_by_card | 2 | - | src/models/qwen4exp/serve/session.hpp:121 |
| kv_back | 2 | - | src/models/qwen4exp/serve/session.hpp:72 |
| prompt_room_wanted | 2 | - | src/models/qwen4exp/serve/session.hpp:78 |
| kv_room_take | 2 | - | src/models/qwen4exp/serve/session.hpp:79 |
| kv_ceiling | 2 | - | src/models/qwen4exp/serve/session.hpp:80 |
| reads_patches | 2 | - | src/models/qwen4exp/serve/session.hpp:109 |
| prefill_alone_min_rows | 1 | - | src/models/qwen4exp/serve/session.hpp:31 |
| prefill_mixed_images | 1 | - | src/models/qwen4exp/serve/session.hpp:37 |
| window_rows_class | 1 | - | src/models/qwen4exp/serve/session.hpp:44 |
| decode_batch | 1 | include/basalt/model/batch_driver.hpp:68 | - |
| decode_batch_stage1 | 1 | include/basalt/model/batch_driver.hpp:246 | - |
| prepare | 1 | - | src/models/qwen4exp/serve/session.hpp:39 |
| set_logit_bias | 1 | - | src/models/qwen4exp/serve/session.hpp:64 |
| set_control_vector | 1 | - | src/models/qwen4exp/serve/session.hpp:66 |
| prompt_fold_turn_limit | 1 | - | src/models/qwen4exp/serve/session.hpp:53 |
| set_low_memory | 1 | - | src/models/qwen4exp/serve/session.hpp:118 |
| set_vram_reserve | 1 | - | src/models/qwen4exp/serve/session.hpp:119 |
| cells_capture_bytes | 1 | - | src/models/qwen4exp/serve/session.hpp:87 |
| save_park_cells | 1 | - | src/models/qwen4exp/serve/session.hpp:91 |
| reuses_restored_cells | 1 | - | src/models/qwen4exp/serve/session.hpp:86 |
| save_reusing_cells | 1 | - | src/models/qwen4exp/serve/session.hpp:93 |
| copies_cells | 1 | - | src/models/qwen4exp/serve/session.hpp:96 |
| can_copy_cells_from | 1 | - | src/models/qwen4exp/serve/session.hpp:99 |
| copy_cells_from | 1 | - | src/models/qwen4exp/serve/session.hpp:100 |
| copy_idle_end | 1 | - | src/models/qwen4exp/serve/session.hpp:98 |
| cells_source | 1 | - | src/models/qwen4exp/serve/session.hpp:102 |
| restore_cells_read | 1 | - | src/models/qwen4exp/serve/session.hpp:103 |
| disk_row_cells | 1 | - | src/models/qwen4exp/serve/session.hpp:105 |
| kv_by_card | 1 | - | src/models/qwen4exp/serve/session.hpp:75 |
| kv_unmapped_by_card | 1 | - | src/models/qwen4exp/serve/session.hpp:76 |
| expert_map | 1 | - | src/models/qwen4exp/serve/session.hpp:122 |
| info_words | 1 | - | src/models/qwen4exp/serve/session.hpp:123 |
| kv_room_wanted | 1 | - | src/models/qwen4exp/serve/session.hpp:77 |
| take_vram_line | 1 | - | src/models/qwen4exp/serve/session.hpp:81 |
| encode_image | 1 | - | src/models/qwen4exp/serve/session.hpp:111 |
| encode_patches | 1 | - | src/models/qwen4exp/serve/session.hpp:113 |
| images_begin | 1 | - | src/models/qwen4exp/serve/session.hpp:110 |
| images_done | 1 | - | src/models/qwen4exp/serve/session.hpp:114 |
| prefill_embeddings | 1 | - | src/models/qwen4exp/serve/session.hpp:115 |

## Never called from serve

- batch_capacity
- split_pipeline_overlap_check

## Scheduler files

Every file in src/program/serve. "includes" counts the #include lines that reach B/include
(targets under basalt/) or a local file of the same directory.

| file | lines | ModelSession methods called | includes |
|---|---|---|---|
| session_engine.hpp | 13 | 0 | 2 |
| idle_expiry.hpp | 24 | 0 | 0 |
| trace_reply.hpp | 24 | 0 | 0 |
| park_due.hpp | 30 | 0 | 0 |
| card_kv.hpp | 33 | 0 | 0 |
| request.cpp | 35 | 0 | 1 |
| logprobs.hpp | 39 | 0 | 1 |
| reply_rows.hpp | 39 | 0 | 0 |
| sleep_order.hpp | 41 | 0 | 0 |
| stay_awake_sync.hpp | 44 | 0 | 0 |
| slot_window.hpp | 47 | 0 | 3 |
| media_cache.hpp | 54 | 0 | 0 |
| request_image.cpp | 58 | 0 | 2 |
| first_token_timing.hpp | 72 | 0 | 0 |
| prompt_handles.cpp | 105 | 0 | 3 |
| request_prefill.cpp | 115 | 0 | 2 |
| prompt_window.hpp | 133 | 0 | 0 |
| console_stats.hpp | 142 | 0 | 0 |
| prefix_anchor.hpp | 175 | 0 | 0 |
| session_engine.cpp | 194 | 11 | 1 |
| request.hpp | 243 | 0 | 1 |
| request_finish.cpp | 264 | 1 | 2 |
| session_park.cpp | 286 | 8 | 2 |
| session_request.cpp | 306 | 19 | 1 |
| request_parse.cpp | 308 | 1 | 4 |
| prompt_parts.hpp | 313 | 0 | 1 |
| session_swap.cpp | 321 | 13 | 1 |
| decode_gaps.hpp | 357 | 0 | 2 |
| decode_loop.hpp | 367 | 7 | 5 |
| session_runtime.hpp | 375 | 22 | 21 |
| commands.cpp | 393 | 1 | 5 |
| session_pool.cpp | 400 | 12 | 1 |
| session_write.cpp | 473 | 15 | 2 |
| session_request_read.cpp | 542 | 16 | 1 |
| batch_plan.hpp | 544 | 0 | 1 |
| slot_window.cpp | 559 | 14 | 12 |
| protocol.cpp | 578 | 0 | 5 |
| request_restore.cpp | 578 | 1 | 3 |
| state.hpp | 685 | 0 | 34 |
| runtime.cpp | 694 | 3 | 6 |
| batch_round.cpp | 784 | 21 | 11 |
| **total** | **10787** |  | **136** |

## Commands

Protocol command words that src/program/serve/protocol.cpp and src/program/serve/commands.cpp
compare against (== or rfind), with file:line.

| command | compared at |
|---|---|
| BGEN | commands.cpp:55, commands.cpp:364 |
| BGENI | commands.cpp:55, commands.cpp:364, commands.cpp:365 |
| BGENT | protocol.cpp:458 |
| BSTOP | commands.cpp:260 |
| BYIELD | commands.cpp:265 |
| CACHE CLEAR | commands.cpp:283 |
| ENC | commands.cpp:266 |
| ENCM | commands.cpp:266 |
| ENCV | commands.cpp:266 |
| ERR_GENT | commands.cpp:341 |
| GEN | commands.cpp:53 |
| GENI | commands.cpp:53 |
| GENT | protocol.cpp:372, protocol.cpp:458 |
| PFREE | commands.cpp:337 |
| PMATCH | commands.cpp:337 |
| PROMPT | protocol.cpp:372, protocol.cpp:373, protocol.cpp:424, protocol.cpp:459, protocol.cpp:460 |
| PROMPTI | protocol.cpp:454 |
| QUIT | commands.cpp:384 |
| SGEN | commands.cpp:54, commands.cpp:351 |
| SGENI | commands.cpp:54, commands.cpp:351, commands.cpp:352 |
| SGENT | protocol.cpp:458 |
| SLEEP | commands.cpp:298, commands.cpp:328 |
| STATS | commands.cpp:331 |
| STOP | protocol.cpp:442 |
| TRACE | protocol.cpp:443, commands.cpp:175, commands.cpp:287 |
| VRAM | commands.cpp:270 |
| WAKE | commands.cpp:298 |

## Basalt 0.11.0

Re-mapped 2026-12-23 from the v0.11.0 tag (shallow clone in scratch/e5/basalt-011-src,
CMakeLists.txt:13 `project(basalt VERSION 0.11.0)`), with the same tool
(`python3 tools/e5_seam.py scratch/e5/basalt-011-src` -> scratch/e5/seam-0110.md;
the 0.9.0 map above is scratch/e5/seam-090.md). The tool no longer prints a hardcoded
version: it reads it from the tree's CMakeLists.txt, so one tool works on both trees.

Counts (0.9.0 -> 0.11.0):

| | 0.9.0 | 0.11.0 |
|---|---|---|
| ModelSession virtual methods in adapter.hpp | 101 | 118 |
| Used seam (call site in serve + override) | 87 | 93 |
| ModelSession methods never called from serve | 2 | 3 |
| Scheduler files (src/program/serve) | 10787 lines, 136 includes | 11852 lines, 143 includes |

New ModelSession methods (17; one line each from the header comment in adapter.hpp):

- prompt_checkpoint_rows: spacing of the checkpoints inside a long prompt part; the read is cut at multiples of it.
- max_lookup_window: rows the session can verify from an exact history match (prompt lookup); neural draft storage still uses max_window().
- solo_series_rows: rows a lone slot may borrow from otherwise idle capacity for a complete series proposal (0 keeps the usual lookup limit).
- draft_on_admission: whether a solo slot may take drafts from the request that drew its first token in this session.
- skip_draft_for_series: whether a fully verified greedy series of this width can save the next neural draft pass.
- checkpoint_lag_rows: most rows a prompt read may run past a checkpoint position before the checkpoint is saved there (0: no lag).
- document_checkpoints: whether a solo prompt may stop after a repeated document to save an ordinary checkpoint.
- prompt_fold_rows: with prompt folding on, rows of one slot's forced prompt window inside a batch window (0: max_window()).
- prompt_fold_with_company: with prompt folding on, whether a prompt folds only beside company (another request waiting or another slot still reading).
- prompt_fold_read_limit: with prompt folding on, the most rows before a prompt's last token that fold (default: no limit).
- prompt_fold_headless: with prompt folding on, whether a slot's forced prompt rows ask for no head (their picks are never used).
- first_window_rows: rows the first decode window of a request may hold when it reads a prompt's tail past a turn checkpoint.
- owns_side_table: no comment of its own; it is the default inside lookup_fill_cap (a model that owns a per-token side table).
- lookup_fill_cap: the proposals a window's prompt lookup may carry to replace a drafter's launch (side-table models: the window's own room; others: LONG_ORDER).
- kv_fits_after: whether this session could back `positions` from its shared KV pool once another session `freed` gave its backing back (1 yes, 0 no, -1 unknown/not pool-limited).
- encode_video: for a model that reads video through its own processor: the video file sampled at `fps`, at most `max_frames`, encoded a two-frame group at a time via `group(rows, n)`.
- reads_video: no comment of its own; it names the models encode_video is for (video through the model's own processor).

Removed: none.

Changed signature (2):

- full_draft_windows() -> full_draft_windows(int slots): a model whose batch rounds of `slots` running slots always draft and give every slot its whole draft window within round_rows().
- prefill_embeddings(rows, n_rows, pos, grid) -> prefill_embeddings(rows, n_rows, pos, grid, const PrefillCallbacks& = {}): the new trailing callbacks parameter (default {}), feeding embedding rows at positions pos.. instead of token embeddings.

The engine-side contracts (from the code):

- run_session (src/program/serve/session_engine.hpp): unchanged — same signature in both trees, `int run_session(CommonOptions&, basalt::core::ModelFile&, const basalt::model::ModelAdapter&, basalt::model::Started&)`.
- PrefillRequest (adapter.hpp): its progress, live and stop callback fields moved to a new base struct PrefillCallbacks, and PrefillRequest now derives from it (`struct PrefillRequest : PrefillCallbacks`); the remaining fields are the same, none added or removed.
- DecodeRequest: unchanged (same 11 fields, same order, in both trees).
- Started: unchanged (same 2 fields: `model`, `sessions`).

