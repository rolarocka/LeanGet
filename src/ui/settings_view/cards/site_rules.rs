use super::*;

impl SettingsView {
    pub(crate) fn card_site_rules(
        &mut self,
        theme: ThemeTokens,
        cfg: &crate::config::Config,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        self.current_card = "card-rules";
        section_card(theme, "Per-Domain Site Rules", "card-rules")
            .anchor_scroll(Some(self.card_anchor("card-rules")))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        // Visible field labels: placeholders vanish as soon as the user types.
                        div()
                            .flex()
                            .gap_1p5()
                            .text_size(crate::ui::theme::metrics::TEXT_CAPTION)
                            .text_color(theme.text_muted)
                            .child(div().w(px(170.0)).child("Domain"))
                            .child(div().w(px(160.0)).child("Subfolder (optional)"))
                            .child(div().w(px(105.0)).child("Segments (1–8)")),
                    )
                    .child(
                        // LG-R18-005: semantics note — rules are matched when a
                        // download is queued; after a redirect the final host's
                        // rule may still cap segments, but the intake-chosen
                        // subfolder stands.
                        div()
                            .text_size(crate::ui::theme::metrics::TEXT_CAPTION)
                            .text_color(theme.text_muted)
                            .child(
                                "Applies to queued downloads. After a redirect, the final host's \
                                 rule can still cap segments; the subfolder is chosen when queued.",
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .flex_wrap()
                            .gap_1p5()
                            .child(div().w(px(170.0)).child(self.rule_domain_input.clone()))
                            .child(div().w(px(160.0)).child(self.rule_subfolder_input.clone()))
                            .child(div().w(px(105.0)).child(self.rule_conns_input.clone()))
                            .child(self.focusable_chip(
                                "add-site-rule",
                                action_chip(theme, "add-site-rule", "Add Rule", true),
                                true,
                                theme,
                                window,
                                cx,
                                |this, _, cx| this.add_site_rule(cx),
                            )),
                    )
                    .when_some(self.rule_error.clone(), |el, err| {
                        el.child(
                            div()
                                .text_size(px(13.0))
                                .text_color(theme.danger)
                                .child(err),
                        )
                    })
                    .children(cfg.site_rules.iter().enumerate().map(|(idx, rule)| {
                        let dom = rule.domain.clone();
                        let summary = format!(
                            "{} → {} ({} segs){}",
                            rule.domain,
                            rule.subfolder.as_deref().unwrap_or("default"),
                            rule.max_connections
                                .map(|n| n.to_string())
                                .unwrap_or_else(|| "auto".to_string()),
                            if rule.show_mini { " · Mini" } else { "" }
                        );
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .px_1()
                            .py_1()
                            .border_t_1()
                            .border_color(theme.border)
                            .text_size(px(13.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .line_clamp(1)
                                    .text_ellipsis()
                                    .id(("rule-summary", idx))
                                    .tooltip(text_tooltip(theme, summary.clone()))
                                    .child(summary),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .child(self.focusable_chip(
                                        SharedString::from(format!("rule-mini-{idx}")),
                                        action_chip(
                                            theme,
                                            SharedString::from(format!("rule-mini-{idx}")),
                                            "Mini",
                                            rule.show_mini,
                                        ),
                                        rule.show_mini,
                                        theme,
                                        window,
                                        cx,
                                        {
                                            let d = dom.clone();
                                            move |this, _, cx| {
                                                this.shared.update_config(|c| {
                                                    if let Some(r) = c
                                                        .site_rules
                                                        .iter_mut()
                                                        .find(|r| r.domain == d)
                                                    {
                                                        r.show_mini = !r.show_mini;
                                                    }
                                                });
                                                let rules =
                                                    this.shared.config_snapshot().site_rules;
                                                this.shared.engine.set_site_rules(rules);
                                                cx.notify();
                                            }
                                        },
                                    ))
                                    .child(
                                        self.focusable_chip(
                                            SharedString::from(format!("rule-del-{idx}")),
                                            action_chip(
                                                theme,
                                                SharedString::from(format!("rule-del-{idx}")),
                                                "×",
                                                false,
                                            )
                                            .tooltip(
                                                crate::ui::text_tooltip(theme, "Delete site rule"),
                                            ),
                                            false,
                                            theme,
                                            window,
                                            cx,
                                            move |this, _, cx| {
                                                this.shared.update_config(|c| {
                                                    c.site_rules.retain(|r| r.domain != dom);
                                                });
                                                let rules =
                                                    this.shared.config_snapshot().site_rules;
                                                this.shared.engine.set_site_rules(rules);
                                                cx.notify();
                                            },
                                        ),
                                    ),
                            )
                    })),
            )
    }
}
