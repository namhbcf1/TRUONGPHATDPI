fn label(p: &Painter, at: Pos2, align: Align2, size: f32, color: Color32, s: impl ToString) {
    p.text(at, align, s, FontId::proportional(size), color);
}
fn label_wrap(p: &Painter, at: Pos2, size: f32, color: Color32, max_width: f32, s: impl ToString) {
    let galley = p.layout(s.to_string(), FontId::proportional(size), color, max_width.max(120.0));
    p.galley(at, galley, color);
}
fn rotor(p: &Painter, o: Pos2, r: f32, color: Color32) {
    for i in 0..6 {
        let a = i as f32 * std::f32::consts::TAU / 6.;
        let v = |t: f32, l: f32| o + Vec2::angled(a + t) * l * r;
        p.add(Shape::convex_polygon(
            vec![
                v(0., 0.26),
                v(0.06, 0.72),
                v(0.22, 0.95),
                v(0.48, 1.),
                v(0.82, 0.94),
                v(0.66, 0.55),
                v(0.45, 0.26),
            ],
            color,
            Stroke::NONE,
        ));
    }
    p.circle_filled(o, r * 0.17, color);
}
fn choice(
    ui: &mut Ui,
    r: Rect,
    key: impl std::hash::Hash,
    title: &str,
    sub: &str,
    selected: bool,
    enabled: bool,
) -> bool {
    let resp = ui.interact(
        r,
        ui.id().with(key),
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    let hover = resp.hovered() && enabled;
    let p = ui.painter();
    let fg = if selected {
        WHITE
    } else if !enabled {
        FG_MUTE
    } else {
        WHITE
    };
    p.rect(
        r,
        RADIUS_CTRL,
        if selected {
            mix(PANEL_HI, ACCENT_FILL, 0.35)
        } else if hover {
            CONTROL_HOVER
        } else {
            PANEL_HI
        },
        Stroke::new(
            1_f32,
            if selected {
                ACCENT
            } else if hover || resp.has_focus() {
                HAIR_HI
            } else {
                LINE
            },
        ),
    );
    if selected {
        p.rect_filled(Rect::from_min_size(r.left_top(), vec2(2.0, r.height())), 0.0, ACCENT);
    }
    label(
        p,
        r.left_center() + vec2(15., 0.),
        Align2::LEFT_CENTER,
        15.,
        fg,
        title,
    );
    label(
        p,
        r.right_center() - vec2(15., 0.),
        Align2::RIGHT_CENTER,
        14.,
        if selected { ACCENT } else { DIM },
        sub,
    );
    resp.on_hover_cursor(if enabled {
        CursorIcon::PointingHand
    } else {
        CursorIcon::Default
    })
    .clicked()
}
fn scale_value(x: f32, l: f32, r: f32, min: i32) -> i32 {
    min + (((x - l) / (r - l)).clamp(0., 1.) * (100 - min) as f32).round() as i32
}
fn track(ui: &mut Ui, r: Rect, min: i32, val: &mut i32, enabled: bool) -> bool {
    let response = ui.interact(
        r,
        ui.id().with("scale"),
        if enabled {
            Sense::click_and_drag()
        } else {
            Sense::hover()
        },
    );
    let mut commit = false;
    if enabled {
        if response.is_pointer_button_down_on() || response.clicked() || response.drag_stopped() {
            if let Some(pos) = response.interact_pointer_pos() {
                *val = scale_value(pos.x, r.left(), r.right(), min);
            }
            commit = response.clicked() || response.drag_stopped();
        }
        if response.has_focus() {
            let step = ui.input(|i| {
                i.key_pressed(Key::ArrowRight) as i32 - i.key_pressed(Key::ArrowLeft) as i32
            });
            if step != 0 {
                *val = (*val + step).clamp(min, 100);
                commit = true
            }
        }
    }
    let p = ui.painter();
    let center = r.center().y;
    let tip = r.left() + r.width() * ((*val - min) as f32 / (100 - min) as f32);
    let line = |a, b| Rect::from_min_max(pos2(a, center - 3.), pos2(b, center + 3.));
    p.rect(line(r.left(), r.right()), 2., WELL, Stroke::new(1_f32, LINE));
    p.rect_filled(line(r.left(), tip), 2., if enabled { ACCENT_FILL } else { FG_MUTE });
    for i in (min..=100).step_by(10) {
        let x = r.left() + r.width() * (i - min) as f32 / (100 - min) as f32;
        p.line_segment(
            [pos2(x, center + 15.), pos2(x, center + 19.)],
            Stroke::new(1_f32, DIM),
        );
        label(
            p,
            pos2(x, center + 31.),
            Align2::CENTER_CENTER,
            12.,
            DIM,
            format!("{i}%"),
        );
    }
    let handle = Rect::from_center_size(pos2(tip, center), vec2(10., 18.));
    p.rect(
        handle,
        2.,
        if enabled { WHITE } else { FG_MUTE },
        Stroke::new(1_f32, if enabled { ACCENT } else { LINE }),
    );
    response.on_hover_cursor(if enabled {
        CursorIcon::PointingHand
    } else {
        CursorIcon::Default
    });
    commit
}
fn fan_panel(
    ui: &mut Ui,
    fan: &Fan,
    target: &mut i32,
    waiting: bool,
    live: bool,
    tach: Option<i32>,
    history: &std::collections::VecDeque<(Instant, i32)>,
    fine: &mut bool,
) -> Option<i32> {
    if fan.id.starts_with("/wmi/") {
        let mut command = None;
        ui.group(|ui| {
            ui.strong(&fan.name);
            ui.label("Chọn chế độ hiệu năng của máy. Firmware tự điều chỉnh tốc độ quạt.");
            ui.horizontal_wrapped(|ui| {
                for (value, title) in [(0, "Cân bằng"), (50, "Yên tĩnh"), (100, "Hiệu năng cao")] {
                    let button = egui::SelectableLabel::new(fan.manual == value && live, title);
                    if ui.add_enabled(live && !waiting, button).clicked() {
                        command = Some(value);
                    }
                }
            });
            if waiting {
                ui.label("Đang chờ WMI phản hồi…");
            } else {
                ui.label("Một số máy yêu cầu cắm sạc để bật hiệu năng cao.");
            }
        });
        return command;
    }
    let ec = fan.id == "/ec/fan" || fan.id == "/ec/cpu" || fan.id == "/ec/gpu";
    let enabled = live && !waiting && (ec || safe(fan.temp));
    let min = if ec { 40 } else { 30 };
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 418.), Sense::hover());
    let p = ui.painter().clone();
    let w = rect.width();
    let at = |x, y| rect.min + vec2(x, y);
    let area = |x, y, a, b| Rect::from_min_size(at(x, y), vec2(a, b));
    p.rect(rect, RADIUS_CTRL, PANEL, Stroke::new(1_f32, LINE));
    let o = at(131., 126.);
    let color = if !live {
        FG_MUTE
    } else if fan.manual == 100 {
        GOLD
    } else {
        ACCENT
    };
    let value = if live && ec {
        tach.map(|n| format!("{}", (n + 5) / 10 * 10))
            .unwrap_or_else(|| "--".into())
    } else if live && fan.value >= 0 {
        format!("{}%", fan.value)
    } else {
        "--".into()
    };
    for i in 0..61 {
        let dir = Vec2::angled((135. + 4.5 * i as f32).to_radians());
        let on = live
            && if ec {
                tach.is_some_and(|n| n * 60 >= i * 7000)
            } else {
                fan.value * 60 > i * 100 || fan.value == 100
            };
        p.line_segment(
            [o + dir * if i % 5 == 0 { 87. } else { 91. }, o + dir * 100.],
            Stroke::new(2.5_f32, if on { color } else { LINE }),
        );
    }
    p.circle_filled(o, 79., WELL);
    p.circle_stroke(o, 79., Stroke::new(1_f32, LINE));
    rotor(&p, o - vec2(0., 44.), 14., if live { color } else { FG_MUTE });
    p.text(
        o,
        Align2::CENTER_CENTER,
        value,
        FontId::new(38., FontFamily::Monospace),
        WHITE,
    );
    label(
        &p,
        o + vec2(0., 36.),
        Align2::CENTER_CENTER,
        13.,
        DIM,
        if ec {
            "RPM ước tính"
        } else {
            "PWM báo về"
        },
    );
    label(
        &p,
        at(131., 220.),
        Align2::CENTER_CENTER,
        14.,
        color,
        if !live {
            "Mất kết nối".into()
        } else if ec && fan.manual == 100 {
            "Cooler Boost".into()
        } else if fan.manual == 0 {
            "Tự động".into()
        } else {
            format!("Lệnh EC  {}%", fan.value)
        },
    );
    let x = 263.;
    let bw = (w - x - 34.) / 2.;
    let mut action = None;
    label(
        &p,
        at(x, 36.),
        Align2::LEFT_CENTER,
        20.,
        WHITE,
        fan.name.chars().take(26).collect::<String>(),
    );
    let preset = [
        ("Tự động", 0),
        ("Nhẹ", if ec { 50 } else { 40 }),
        ("Vừa", if ec { 60 } else { 65 }),
        ("Mạnh", 100),
    ];
    for (idx, (title, v)) in preset.into_iter().enumerate() {
        let sub = if v == 0 {
            "Auto".into()
        } else {
            format!("{v}%")
        };
        if choice(
            ui,
            area(
                x + (idx % 2) as f32 * (bw + 10.),
                64. + (idx / 2) as f32 * 63.,
                bw,
                53.,
            ),
            idx,
            title,
            &sub,
            live && fan.manual == v,
            enabled || (v == 0 && live && !waiting),
        ) {
            *target = if v == 0 { fan.value.clamp(min, 100) } else { v };
            action = Some(v);
        }
    }
    let msg = if !live {
        "Đang chờ dữ liệu…"
    } else if waiting {
        "Đang xác nhận với bộ điều khiển…"
    } else if !enabled {
        "Đã khóa do nhiệt độ hoặc mất cảm biến"
    } else if ec && fan.manual > 0 && fan.value > fan.manual {
        "Máy tự tăng cao hơn mức tối thiểu."
    } else if ec && fan.manual == 100 {
        "Cooler Boost đang bật."
    } else if ec && fan.manual > 0 && fan.value < fan.manual {
        "EC đang báo thấp hơn mức đặt."
    } else if ec {
        "Mạnh 100% bật Cooler Boost."
    } else {
        "Chọn mức để áp dụng ngay."
    };
    label_wrap(
        &p,
        at(x, 206.),
        13.5,
        if waiting { GOLD } else { DIM },
        w - x - 24.,
        msg,
    );
    p.line_segment([at(24., 247.), at(w - 24., 247.)], Stroke::new(1_f32, LINE));
    if ec {
        if choice(
            ui,
            area(w - 159., 262., 135., 36.),
            "view",
            if *fine { "Xem RPM" } else { "Chỉnh lệnh %" },
            "",
            false,
            true,
        ) {
            *fine = !*fine;
        }
        if !*fine {
            label(
                &p,
                at(26., 279.),
                Align2::LEFT_CENTER,
                14.5,
                WHITE,
                "Biểu đồ tốc độ quạt (60 giây)",
            );
            let chart = area(26., 308., w - 52., 59.);
            let plot_well = Rect::from_min_max(pos2(chart.left() + 40., chart.top()), chart.max);
            p.rect(plot_well, RADIUS_CTRL, WELL, Stroke::new(1_f32, LINE));
            for (i, s) in ["7000", "3500", "0"].iter().enumerate() {
                let y = chart.top() + chart.height() * i as f32 / 2.;
                p.text(
                    pos2(chart.left(), y),
                    Align2::LEFT_CENTER,
                    *s,
                    FontId::new(10.5, FontFamily::Monospace),
                    DIM,
                );
                if i == 1 {
                    p.line_segment(
                        [pos2(plot_well.left(), y), pos2(plot_well.right(), y)],
                        Stroke::new(1_f32, LINE),
                    );
                }
            }
            if live && tach.is_some() {
                let end = history.back().map(|x| x.0).unwrap_or_else(Instant::now);
                let pts: Vec<_> = history
                    .iter()
                    .map(|(t, rpm)| {
                        pos2(
                            chart.right()
                                - (chart.width() - 40.)
                                    * (end.duration_since(*t).as_secs_f32() / 60.).min(1.),
                            chart.bottom() - chart.height() * (*rpm as f32 / 7000.).min(1.),
                        )
                    })
                    .collect();
                if let Some(pt) = pts.last() {
                    p.circle_filled(*pt, 3., ACCENT);
                }
                if pts.len() > 1 {
                    p.add(Shape::line(pts, Stroke::new(1.6_f32, ACCENT)));
                }
            } else {
                label(
                    &p,
                    plot_well.center(),
                    Align2::CENTER_CENTER,
                    13.,
                    FG_MUTE,
                    "Chưa nhận được xung quạt",
                );
            }
            label_wrap(
                &p,
                at(26., 374.),
                12.5,
                DIM,
                w - 52.,
                "RPM tính từ xung quạt. Mức % là lệnh tối thiểu, máy có thể tự tăng khi nóng.",
            );
            return action;
        }
    }
    let commit = track(ui, area(39., 313., w - 78., 36.), min, target, enabled);
    if commit {
        action = Some(*target)
    }
    label(
        &p,
        at(26., 284.),
        Align2::LEFT_CENTER,
        17.,
        WHITE,
        if fan.manual == 0 && !waiting {
            "Kéo để đặt mức thủ công"
        } else if ec {
            "Mức lệnh tối thiểu"
        } else {
            "Mức đặt PWM"
        },
    );
    label(
        &p,
        at(w - if ec { 178. } else { 26. }, 283.),
        Align2::RIGHT_CENTER,
        22.,
        ACCENT,
        format!("{}%", target),
    );
    label_wrap(
        &p,
        at(26., 374.),
        12.5,
        DIM,
        w - 52.,
        if ec {
            "Thả để gửi lệnh. Nhiều mức % có thể cho cùng tốc độ. Máy tự tăng quạt khi nóng."
        } else {
            "Thả thanh để áp dụng. Chỉ chọn đúng kênh quạt."
        },
    );
    action
}

#[test]
fn drag_release() {
    let ctx = Context::default();
    let mut v = 60;
    for (x, down, expected) in [
        (198., true, false),
        (200., true, false),
        (410., true, false),
        (410., false, true),
    ] {
        let pos = pos2(x, 40.);
        let mut events = vec![Event::PointerMoved(pos)];
        if x == 200. || !down {
            events.push(Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed: down,
                modifiers: Modifiers::NONE,
            });
        }
        let _ = ctx.run(
            RawInput {
                events,
                ..Default::default()
            },
            |ctx| {
                CentralPanel::default().show(ctx, |ui| {
                    let changed = track(
                        ui,
                        Rect::from_min_max(pos2(100., 20.), pos2(700., 60.)),
                        40,
                        &mut v,
                        true,
                    );
                    assert_eq!(changed, expected);
                });
            },
        );
    }
    assert_eq!(v, 71);
}
#[test]
fn exact_scale() {
    for i in 40..=100 {
        assert_eq!(scale_value((i - 40) as f32 * 10., 0., 600., 40), i);
    }
}
