use super::*;

impl SettingsView {
    pub(crate) fn card_schedule(
        &mut self,
        theme: ThemeTokens,
        cfg: &crate::config::Config,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        self.current_card = "card-schedule";
        section_card(theme, "Night Mode / Download Schedule", "card-schedule")
            .anchor_scroll(Some(self.card_anchor("card-schedule")))
            .child(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .flex_wrap()
                        .gap_2()
                        .child(self.focusable_chip(
                            "toggle-sched-enabled",
                            action_chip(
                                theme,
                                "toggle-sched-enabled",
                                if cfg.schedule.enabled {
                                    "Schedule: On"
                                } else {
                                    "Schedule: Off"
                                },
                                cfg.schedule.enabled,
                            ),
                            cfg.schedule.enabled,
                            theme,
                            window,
                            cx,
                            |this, _, cx| {
                                let mut sched = this.shared.config_snapshot().schedule;
                                sched.enabled = !sched.enabled;
                                this.shared.update_config(|c| c.schedule = sched);
                                this.shared.engine.set_schedule(sched);
                                cx.notify();
                            },
                        ))
                        .child(
                            div().w(px(84.0)).child(self.schedule_start_input.clone()),
                        )
                        .child(div().text_size(px(13.0)).text_color(theme.text_muted).child("to"))
                        .child(
                            div().w(px(84.0)).child(self.schedule_end_input.clone()),
                        )
                        .child(self.focusable_chip(
                            "apply-sched",
                            action_chip(theme, "apply-sched", "Set Hours", false),
                            false,
                            theme,
                            window,
                            cx,
                            |this, _, cx| this.apply_schedule_hours(cx),
                        )),
                )
                .child(
                    div()
                        .text_size(crate::ui::theme::metrics::TEXT_CAPTION)
                        .text_color(theme.text_muted)
                        .child(
                            "Queued downloads only start between these hours (0–23, local time). Equal start and end hours mean no window (never starts). Press Set Hours to apply.",
                        ),
                )
                .when_some(self.schedule_error.clone(), |el, err| {
                    el.child(div().text_size(px(13.0)).text_color(theme.danger).child(err))
                }),
        )
    }
}
