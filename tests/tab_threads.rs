//! Headless embedding with a thread for each tab.
mod common;
include!("common/desktop.rs");

mod tests {
    #[test]
    fn internal_settings_button_opens_only_the_native_menu() {
        super::internal_settings_button_opens_only_the_native_menu()
    }

    #[test]
    fn page_context_menu_is_cancelable_and_bound_to_one_gesture() {
        super::page_context_menu_is_cancelable_and_bound_to_one_gesture()
    }

    #[test]
    fn window_and_second_tab_progress_while_first_script_is_running() {
        super::window_and_second_tab_progress_while_first_script_is_running()
    }
    #[test]
    fn navigation_interrupts_a_script_and_prevents_old_status_or_pixels() {
        super::navigation_interrupts_a_script_and_prevents_old_status_or_pixels()
    }
    #[test]
    fn frames_pixels_input_scrolling_and_navigation_are_in_order() {
        super::frames_pixels_input_scrolling_and_navigation_are_in_order()
    }
    #[test]
    fn trusted_fullscreen_ui_exits_and_cannot_reenter_from_a_stale_frame() {
        super::trusted_fullscreen_ui_exits_and_cannot_reenter_from_a_stale_frame()
    }
    #[test]
    fn tab_frame_matches_the_local_renderer_and_cannot_cover_window_chrome() {
        super::tab_frame_matches_the_local_renderer_and_cannot_cover_window_chrome()
    }
    #[test]
    fn a_newer_navigation_wins_over_queued_frames_and_slow_scripts() {
        super::a_newer_navigation_wins_over_queued_frames_and_slow_scripts()
    }
    #[test]
    fn closing_the_console_returns_keyboard_focus_to_the_page() {
        super::closing_the_console_returns_keyboard_focus_to_the_page()
    }
    #[test]
    fn hidden_tabs_suspend_animation_frames_and_restore_focus_in_order() {
        super::hidden_tabs_suspend_animation_frames_and_restore_focus_in_order()
    }
    #[test]
    fn gui_controls_and_same_document_actions_do_not_interrupt_running_modules() {
        super::gui_controls_and_same_document_actions_do_not_interrupt_running_modules()
    }
    #[test]
    fn stop_loading_aborts_running_module_and_clears_loading_state_cleanly() {
        super::stop_loading_aborts_running_module_and_clears_loading_state_cleanly()
    }
    #[test]
    fn reduced_motion_ipc_and_scroll_animations_work_across_renderer() {
        super::reduced_motion_ipc_and_scroll_animations_work_across_renderer()
    }
}
