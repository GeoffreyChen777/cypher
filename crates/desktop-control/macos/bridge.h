#pragma once

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

// Must match Rust `SYNTHETIC_EVENT_TAG` ("CYPHERCU" in ASCII).
#define CYPHER_DC_SYNTHETIC_EVENT_TAG ((int64_t)0x4359504845524355LL)

typedef enum {
    CYPHER_DC_OK = 0,
    CYPHER_DC_ERR_UNSUPPORTED = 1,
    CYPHER_DC_ERR_PERMISSION_ACCESSIBILITY = 2,
    CYPHER_DC_ERR_PERMISSION_SCREEN_RECORDING = 3,
    CYPHER_DC_ERR_SELF_BLOCKED = 4,
    CYPHER_DC_ERR_APP_BLOCKED = 5,
    CYPHER_DC_ERR_NOT_FOUND = 6,
    CYPHER_DC_ERR_INVALID_ARGUMENT = 7,
    CYPHER_DC_ERR_STALE_REF = 8,
    CYPHER_DC_ERR_ABORTED = 9,
    CYPHER_DC_ERR_SYSTEM = 10,
} CypherDcStatus;

typedef enum {
    CYPHER_DC_PANE_ACCESSIBILITY = 0,
    CYPHER_DC_PANE_SCREEN_RECORDING = 1,
} CypherDcSettingsPane;

typedef enum {
    CYPHER_DC_TCC_ALREADY_GRANTED = 1,
    CYPHER_DC_TCC_PROMPT_SHOWN = 2,
    CYPHER_DC_TCC_NEEDS_SETTINGS = 3,
} CypherDcTccRequestOutcome;

typedef enum {
    CYPHER_DC_MOUSE_LEFT = 0,
    CYPHER_DC_MOUSE_RIGHT = 1,
    CYPHER_DC_MOUSE_MIDDLE = 2,
} CypherDcMouseButton;

typedef enum {
    CYPHER_DC_ROUTE_BACKGROUND_AX = 0,
    CYPHER_DC_ROUTE_BACKGROUND_PID = 1,
    CYPHER_DC_ROUTE_FOREGROUND = 3,
} CypherDcDeliveryRoute;

typedef struct {
    uint32_t pid;
    uint32_t window_id;
    double origin_x;
    double origin_y;
    double width;
    double height;
    uint64_t epoch;
    uint64_t surface;
} CypherDcTargetWindow;

CypherDcStatus cypher_dc_resolve_window(uint32_t wid, char **json_out, char **err_out);
CypherDcStatus cypher_dc_resolve_surface(char **json_out, char **err_out);

typedef struct {
    uint8_t *bytes;
    size_t len;
    double origin_x;
    double origin_y;
    double logical_width;
    double logical_height;
    double backing_scale;
    uint32_t native_pixel_width;
    uint32_t native_pixel_height;
    uint32_t image_width;
    uint32_t image_height;
    double downscale_factor;
    uint32_t display_id;
    uint32_t window_id;
    size_t excluded_window_count;
} CypherDcScreenshotResult;

typedef bool (*CypherDcCancelCheck)(void *ctx);
typedef void (*CypherDcEscCallback)(void *ctx);

void cypher_dc_free_string(char *ptr);
void cypher_dc_free_bytes(uint8_t *ptr);

void cypher_dc_tcc_status(bool *accessibility, bool *screen_recording, bool *macos_supported);
CypherDcStatus cypher_dc_spi_capabilities(char **json_out, char **err_out);
bool cypher_dc_current_cursor_position(double *x_out, double *y_out);
bool cypher_dc_is_google_chrome(uint32_t pid);
CypherDcStatus cypher_dc_count_modifying_keyboard_taps(uint32_t *count_out, char **err_out);
CypherDcStatus cypher_dc_request_tcc_permission(
    int32_t pane,
    int32_t *outcome_out,
    char **err_out
);
CypherDcStatus cypher_dc_open_system_settings(int32_t pane, char **err_out);

CypherDcStatus cypher_dc_list_windows(
    uint32_t exclude_pid,
    const char *const *blocked_bundle_ids,
    size_t blocked_len,
    char **json_out,
    char **err_out
);

CypherDcStatus cypher_dc_focus_window(
    uint32_t window_id,
    uint32_t exclude_pid,
    const char *const *blocked_bundle_ids,
    size_t blocked_len,
    char **json_out,
    char **err_out
);

CypherDcStatus cypher_dc_frontmost_app(
    uint32_t *pid_out,
    char **bundle_id_out,
    char **app_name_out,
    char **err_out
);

CypherDcStatus cypher_dc_hit_test(
    double x,
    double y,
    const char *const *blocked_bundle_ids,
    size_t blocked_len,
    char **json_out,
    char **err_out
);

CypherDcStatus cypher_dc_inspect_ui(
    uint32_t window_id,
    uint64_t generation,
    uint32_t max_depth,
    uint32_t max_nodes,
    uint32_t exclude_pid,
    const char *const *blocked_bundle_ids,
    size_t blocked_len,
    char **json_out,
    char **err_out
);

CypherDcStatus cypher_dc_ax_press(uint64_t generation, uint64_t native_token, uint32_t exclude_pid,
    const char *const *blocked_bundle_ids, size_t blocked_len, char **err_out);
CypherDcStatus cypher_dc_ax_set_value(
    uint64_t generation,
    uint64_t native_token,
    const char *value_utf8,
    char **err_out
);
CypherDcStatus cypher_dc_ax_menu(
    uint32_t target_pid,
    const char *const *path,
    size_t path_len,
    uint32_t exclude_pid,
    const char *const *blocked_bundle_ids,
    size_t blocked_len,
    char **err_out
);
void cypher_dc_ax_clear_refs(void);

CypherDcStatus cypher_dc_capture_screenshot(
    bool is_window,
    uint32_t target_id,
    bool has_region,
    double region_x,
    double region_y,
    double region_w,
    double region_h,
    uint32_t max_dimension,
    bool is_jpeg,
    float jpeg_quality,
    bool include_cursor,
    bool include_child_windows,
    uint32_t exclude_pid,
    const char *const *blocked_bundle_ids,
    size_t blocked_len,
    CypherDcScreenshotResult *result_out,
    char **err_out
);

typedef bool (*CypherDcAdmit)(void *ctx, void (*send)(void *), void *block);
typedef bool (*CypherDcHitCheck)(const void *policy, double x, double y, uint32_t pid, uint32_t wid);
void cypher_dc_set_hit_check(CypherDcHitCheck check, const void *policy);
bool cypher_dc_enter(CypherDcTargetWindow target, const char *bundle, bool foreground,
                     CypherDcCancelCheck check, CypherDcAdmit admit, void *ctx);
void cypher_dc_leave(void);

CypherDcStatus cypher_dc_enforce_bg_focus(
    uint32_t target_pid,
    uint32_t window_id,
    uint32_t exclude_pid,
    const char *const *blocked_bundle_ids,
    size_t blocked_len,
    char **err_out
);
void cypher_dc_release_bg_focus(void);

CypherDcStatus cypher_dc_present_window_for_user(
    uint32_t pid,
    uint32_t window_id,
    uint32_t exclude_pid,
    const char *const *blocked_bundle_ids,
    size_t blocked_len,
    char **err_out
);

CypherDcStatus cypher_dc_mouse_click_bg(
    const CypherDcTargetWindow *target,
    double x,
    double y,
    int32_t button,
    uint32_t clicks,
    uint32_t exclude_pid,
    const char *const *blocked_bundle_ids,
    size_t blocked_len,
    CypherDcCancelCheck cancel_check,
    void *cancel_ctx,
    int32_t *route_out,
    bool *editor_focus_out,
    char **err_out
);

CypherDcStatus cypher_dc_mouse_move_bg(
    const CypherDcTargetWindow *target,
    double x,
    double y,
    uint32_t exclude_pid,
    const char *const *blocked_bundle_ids,
    size_t blocked_len,
    char **err_out
);

CypherDcStatus cypher_dc_mouse_drag_bg(
    const CypherDcTargetWindow *target,
    double from_x,
    double from_y,
    double to_x,
    double to_y,
    int32_t button,
    uint64_t duration_ms,
    uint32_t exclude_pid,
    const char *const *blocked_bundle_ids,
    size_t blocked_len,
    CypherDcCancelCheck cancel_check,
    void *cancel_ctx,
    char **err_out
);

CypherDcStatus cypher_dc_mouse_scroll_bg(
    const CypherDcTargetWindow *target,
    double x,
    double y,
    int32_t delta_x,
    int32_t delta_y,
    uint32_t exclude_pid,
    const char *const *blocked_bundle_ids,
    size_t blocked_len,
    char **err_out
);

CypherDcStatus cypher_dc_type_utf16_chunk_bg(
    const CypherDcTargetWindow *target,
    const uint16_t *units,
    size_t len,
    uint32_t exclude_pid,
    const char *const *blocked_bundle_ids,
    size_t blocked_len,
    char **err_out
);

CypherDcStatus cypher_dc_press_hotkey_bg(
    const CypherDcTargetWindow *target,
    uint16_t key_code,
    uint64_t modifier_flags,
    uint32_t exclude_pid,
    const char *const *blocked_bundle_ids,
    size_t blocked_len,
    char **err_out
);

CypherDcStatus cypher_dc_esc_monitor_start(
    CypherDcEscCallback callback,
    void *ctx,
    void **handle_out,
    char **err_out
);

void cypher_dc_esc_monitor_stop(void *handle);

typedef enum {
    CYPHER_DC_HUD_MODE_BACKGROUND = 0,
    CYPHER_DC_HUD_MODE_SYSTEM_INPUT = 1,
    CYPHER_DC_HUD_MODE_WAITING = 2,
} CypherDcHudMode;

void cypher_dc_hud_show(uint32_t mode, const char *action_text, const char *target_app);
void cypher_dc_hud_hide(void);
bool cypher_dc_test_hud_contracts(void);

CypherDcStatus cypher_dc_stream_start(
    uint32_t exclude_pid,
    const char *const *blocked_bundle_ids,
    size_t blocked_len,
    char **err_out
);
void cypher_dc_stream_stop(void);

bool cypher_dc_stream_frame_signature(
    uint64_t *sequence_out,
    uint32_t *display_id_out,
    uint16_t *grid_w_out,
    uint16_t *grid_h_out,
    uint8_t *luma_out,
    size_t luma_cap
);

CypherDcStatus cypher_dc_app_identity_for_pid(
    uint32_t pid,
    char **json_out,
    char **err_out
);

CypherDcStatus cypher_dc_resolve_app(
    const char *app_name,
    const char *bundle_id,
    char **json_out,
    char **err_out
);

CypherDcStatus cypher_dc_open_app(
    const char *app_name,
    const char *bundle_id,
    bool activate,
    uint32_t exclude_pid,
    const char *const *blocked_bundle_ids,
    size_t blocked_len,
    char **json_out,
    char **err_out
);

bool cypher_dc_overlay_move(double x, double y, uint32_t duration_ms);
void cypher_dc_overlay_set_pos(double x, double y);
void cypher_dc_overlay_click_ripple(double x, double y, uint32_t clicks);
void cypher_dc_overlay_scroll_pulse(double x, double y, int32_t delta_x, int32_t delta_y);
void cypher_dc_overlay_highlight_rect(double x, double y, double w, double h);
void cypher_dc_overlay_hide(void);

#ifdef __cplusplus
}
#endif
