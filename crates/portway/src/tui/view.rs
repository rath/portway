//! Laying the dashboard out and drawing it. Pure: a `State` and a `Rect` in,
//! cells out, so `TestBackend` can assert on whole screens.

use crate::aliases::{ModelAliases, display};
use std::time::Duration;

use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, BorderType, Cell, Clear, Padding, Paragraph, Row, Sparkline, Table};

use crate::board::{self, compression_status};
use crate::flights::{FlightView, Phase};
use crate::forwarder::Coding;
use crate::logfmt::{self, Level, human, human_count, human_time, human_tok_rate};
use crate::spend;
use crate::telemetry::RequestRecord;
use crate::tui::chart::TwoToneBars;
use crate::tui::state::{
    COLUMNS, Column, Columns, Entry, EventWidths, State, USAGE_REFRESH, mean, percentile,
};
use crate::tui::theme::{self, Theme};

const HUD_HEIGHT: u16 = 5;
const FOOTER_HEIGHT: u16 = 1;
const EVENTS_MIN: u16 = 4;
/// Two borders plus four rows of drawing: two apiece for the up and down
/// sparklines, and enough for the bars to show a difference in height rather
/// than just presence.
const CHART_HEIGHT: u16 = 6;
/// Short terminals prioritize event history over either chart.
const CHARTS_MIN_HEIGHT: u16 = 24;
/// Gutter in front of each sparkline: `↓ down` plus a right-aligned peak.
const LABEL: u16 = 14;
/// Below this the charts stack instead of sitting side by side.
const WIDE: u16 = 80;
const MIN_WIDTH: u16 = 44;

/// What the header line says about the process itself.
pub struct Header {
    pub listen: String,
    pub coding: String,
    /// `Some` when the dashboard is reading another forwarder's database
    /// rather than owning one: what the compressor slot says instead, since
    /// this process never negotiated anything.
    pub watching: Option<Duration>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Charts {
    SideBySide,
    Stacked,
    /// Only room for one, which is the one that moves between requests.
    TrafficOnly,
}

pub struct Panes {
    pub hud: Rect,
    pub models: Option<Rect>,
    pub charts: Option<(Rect, Charts)>,
    pub events: Rect,
    pub footer: Rect,
}

/// Split `area`, dropping the charts first and then the model table when the
/// terminal is too short. `None` means there is no room for a dashboard at all.
///
/// Requests in flight take no part: they come and go several times a turn,
/// and a pane sized by them pushed everything under it up and down with every
/// one. They live in the `f` dialog, over a layout that holds still.
pub fn panes(area: Rect, models: usize, show_charts: bool) -> Option<Panes> {
    if area.width < MIN_WIDTH || area.height < HUD_HEIGHT + FOOTER_HEIGHT + EVENTS_MIN {
        return None;
    }
    let mut spare = area.height - (HUD_HEIGHT + FOOTER_HEIGHT + EVENTS_MIN);

    let table_height = models.min(u16::MAX as usize - 3) as u16 + 3;
    let table = models > 0 && spare >= table_height;
    if table {
        spare -= table_height;
    }

    let charts = if !show_charts || area.height < CHARTS_MIN_HEIGHT {
        None
    } else if area.width >= WIDE && spare >= CHART_HEIGHT {
        Some(Charts::SideBySide)
    } else if spare >= CHART_HEIGHT * 2 {
        Some(Charts::Stacked)
    } else if spare >= CHART_HEIGHT {
        Some(Charts::TrafficOnly)
    } else {
        None
    };
    let chart_height = match charts {
        Some(Charts::Stacked) => CHART_HEIGHT * 2,
        Some(_) => CHART_HEIGHT,
        None => 0,
    };

    let mut constraints = vec![Constraint::Length(HUD_HEIGHT)];
    if table {
        constraints.push(Constraint::Length(table_height));
    }
    if charts.is_some() {
        constraints.push(Constraint::Length(chart_height));
    }
    constraints.push(Constraint::Min(EVENTS_MIN));
    constraints.push(Constraint::Length(FOOTER_HEIGHT));

    let rows = Layout::vertical(constraints).split(area);
    let mut next = 1;
    let models = table.then(|| {
        next += 1;
        rows[next - 1]
    });
    let charts = charts.map(|mode| {
        next += 1;
        (rows[next - 1], mode)
    });
    Some(Panes {
        hud: rows[0],
        models,
        charts,
        events: rows[next],
        footer: rows[next + 1],
    })
}

/// Rows the event pane can show, which is what a page of scrolling moves by:
/// what its border and the column header leave. `EVENTS_MIN` keeps that at
/// one line or more.
pub fn events_height(area: Rect, models: usize, show_charts: bool) -> usize {
    panes(area, models, show_charts)
        .map(|panes| panes.events.height.saturating_sub(3) as usize)
        .unwrap_or(1)
        .max(1)
}

pub fn draw(frame: &mut Frame, state: &State, header: &Header) {
    let t = state.theme;
    let area = frame.area();
    // Everything starts on the theme's own ground; a theme that leaves it to
    // the terminal paints `Reset`, which is what the cell held already.
    frame
        .buffer_mut()
        .set_style(area, Style::default().fg(t.text).bg(t.surface));
    if state.usage_open {
        usage_screen(frame, state, area);
        if state
            .remote
            .as_ref()
            .is_some_and(|remote| !remote.connected)
            && area.height > 0
        {
            frame.render_widget(
                footer(state, area.width),
                Rect::new(area.x, area.bottom() - 1, area.width, 1),
            );
        }
        return;
    }
    let Some(panes) = panes(area, state.recent_models().len(), state.show_charts) else {
        frame.render_widget(
            // Short enough to survive the truncation it is warning about.
            Paragraph::new("too small")
                .style(Style::default().fg(t.bad))
                .alignment(Alignment::Center),
            area,
        );
        return;
    };

    frame.buffer_mut().set_style(
        Rect {
            height: 1,
            ..panes.hud
        },
        Style::new().bg(t.raised),
    );
    frame.render_widget(hud(state, header), panes.hud);
    if let Some(area) = panes.models {
        frame.render_widget(models_table(state, area.width), area);
    }
    if let Some((area, mode)) = panes.charts {
        draw_charts(frame, state, area, mode);
    }
    frame.render_widget(events(state, panes.events.width), panes.events);
    frame.render_widget(footer(state, panes.footer.width), panes.footer);

    if state.flights_open {
        // Keep the live dashboard visible, but reserve color and emphasis for
        // the dialog. Clear below restores normal styles inside its bounds.
        frame.buffer_mut().set_style(
            area,
            Style::default()
                .fg(t.border)
                .bg(t.surface)
                .remove_modifier(Modifier::all()),
        );
        flights_dialog(frame, state, area);
    } else if state.help {
        popup(t, frame, area, "keys", help_lines(t));
    } else if state.picker {
        popup(t, frame, area, "columns", column_lines(state, area.height));
    } else if state.themes {
        popup(t, frame, area, "theme", theme_lines(state, area.height));
    } else if state.detail
        && let Some(record) = state.selected()
    {
        let lines = detail_lines(t, record, &state.aliases);
        let height = usize::from(area.height.saturating_sub(2));
        let max_scroll = lines.len().saturating_sub(height);
        let offset = state.detail_scroll.get().min(max_scroll);
        state.detail_scroll_max.set(max_scroll);
        state.detail_scroll.set(offset);
        let title = if max_scroll > 0 {
            "request · ↑↓ scroll"
        } else {
            "request"
        };
        popup(
            t,
            frame,
            area,
            title,
            lines.into_iter().skip(offset).take(height).collect(),
        );
    }
}

// ------------------------------------------------------------------- flights

/// Past these a prefill reads `slow prefill` and an idle stream `stalled`: the
/// web console's thresholds (`flights.js`), so the two never disagree about
/// the same request.
const SLOW_PREFILL: f64 = 30.0;
const STALLED: f64 = 60.0;

fn is_slow(flight: &FlightView) -> bool {
    flight.phase == Phase::Prefill && flight.age > SLOW_PREFILL
}

fn is_stalled(flight: &FlightView) -> bool {
    flight.phase == Phase::Stream && flight.idle > STALLED
}

fn flight_phase(t: &Theme, flight: &FlightView) -> (&'static str, Color) {
    if is_slow(flight) {
        return ("slow prefill", t.time);
    }
    if is_stalled(flight) {
        return ("stalled", t.bad);
    }
    match flight.phase {
        Phase::Upload => ("upload", t.text),
        Phase::Prefill => ("prefill", t.text),
        Phase::Stream => ("stream", t.good),
    }
}

fn flight_route(flight: &FlightView) -> String {
    format!("{} {}", flight.method, flight.path)
}

/// The size the answer crossed a hop as, for the line's download pair: the
/// upstream hop when it was coded, else the agent leg when the hop recoded
/// it, else nothing.
pub fn down_wire(record: &RequestRecord) -> Option<u64> {
    if record.upstream_encoding != "identity" && record.received_wire > 0 {
        Some(record.received_wire)
    } else if record.received_agent > 0 && record.received_agent != record.received {
        Some(record.received_agent)
    } else {
        None
    }
}

/// A request that named no model — a catalog, a health check — shows a dash
/// where the name would be, rather than a gap that reads as a missing cell.
pub fn shown_model(model: &str) -> &str {
    if model.is_empty() { "-" } else { model }
}

/// What a flight is called in the dialog: the model it asked for, or the
/// upstream it is going to when it asked for none. The dialog has one name
/// column and no detail view, so the most specific name takes it.
fn flight_name(flight: &FlightView) -> &str {
    if flight.model.is_empty() {
        &flight.upstream
    } else {
        &flight.model
    }
}

fn display_width(text: &str) -> usize {
    Span::raw(text).width()
}

/// `text` in `width` terminal columns, ending in an ellipsis when it did not
/// fit: a route cut short otherwise reads as a different, shorter route.
fn clipped(text: &str, width: u16) -> String {
    let limit = width as usize;
    if limit == 0 {
        return String::new();
    }
    if display_width(text) <= limit {
        return text.to_string();
    }
    if limit == 1 {
        return "…".to_string();
    }
    let mut cut = String::new();
    let mut used = 0usize;
    let mut buf = [0u8; 4];
    for ch in text.chars() {
        let w = display_width(ch.encode_utf8(&mut buf));
        if used + w > limit - 1 {
            break;
        }
        cut.push(ch);
        used += w;
    }
    cut.push('…');
    cut
}

fn pad_right(text: &str, width: usize) -> String {
    let fitted = clipped(text, width.min(u16::MAX as usize) as u16);
    let pad = width.saturating_sub(display_width(&fitted));
    format!("{fitted}{}", " ".repeat(pad))
}

/// The flights that are worth a word in the HUD while the dialog is closed:
/// `1 stalled` in red, or `2 slow` when nothing has stalled. `None` while
/// every one of them is moving.
fn flight_alarm(t: &Theme, flights: &[FlightView]) -> Option<(String, Color)> {
    let stalled = flights.iter().filter(|flight| is_stalled(flight)).count();
    let slow = flights.iter().filter(|flight| is_slow(flight)).count();
    match (stalled, slow) {
        (0, 0) => None,
        (0, slow) => Some((format!("{slow} slow"), t.time)),
        (stalled, 0) => Some((format!("{stalled} stalled"), t.bad)),
        (stalled, slow) => Some((format!("{stalled} stalled, {slow} slow"), t.bad)),
    }
}

/// `f`: every request in flight, oldest first, redrawn with each 250ms sample.
///
/// A dialog rather than a pane, so the list can fill and empty without moving
/// the dashboard under it. It is as tall as its rows, up to two thirds of the
/// terminal, and as wide as its columns; its title counts the rows that did
/// not fit.
fn flights_dialog(frame: &mut Frame, state: &State, area: Rect) {
    let t = state.theme;
    let flights = &state.flights;
    // The header row over the rows, or one line of message.
    let body = if flights.is_empty() {
        1
    } else {
        flights.len() + 1
    };
    let tallest = area.height - 2 * (area.height / 6);
    // Two borders and one blank row above and below the content.
    let height = (body + 4).min(tallest as usize) as u16;
    let shown = flights.len().min(height.saturating_sub(5) as usize);
    let columns = FlightColumns::fit(&flights[..shown], area.width, &state.aliases);
    let width = columns.width().min(area.width);
    // Placed as though it held `FLIGHTS_SETTLED` rows, so up to there a
    // request arriving or leaving moves the bottom border, not the title and
    // header the eye is on. Past that it is simply centred.
    let placed = height.max((FLIGHTS_SETTLED + 5).min(tallest));
    // An owning dashboard holds every flight and drops one the moment its
    // event lands, up to a sample before the counter follows. A viewer's
    // snapshot is capped, and its count is the one that knows what was left
    // out.
    let total = if state.recorded {
        state.totals.in_flight.max(flights.len() as u64)
    } else {
        flights.len() as u64
    };
    let more = total.saturating_sub(shown as u64);
    let title = if !state.flights_available {
        "in flight".to_string()
    } else if more > 0 {
        format!("in flight · {total} · +{more} more")
    } else {
        format!("in flight · {total}")
    };
    let block = Block::bordered()
        .border_type(BorderType::Double)
        .title_top(Line::styled(format!(" {title} "), t.title()))
        .title_bottom(
            Line::from(vec![
                Span::styled(
                    " f / esc",
                    Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
                ),
                Span::styled(" close ", Style::default().fg(t.dim)),
            ])
            .right_aligned(),
        )
        .border_style(Style::default().fg(t.accent))
        .style(Style::default().fg(t.text).bg(t.raised))
        .padding(Padding::new(
            columns.side_padding,
            columns.side_padding,
            1,
            1,
        ));
    let box_area = Rect {
        x: area.x + (area.width - width) / 2,
        y: area.y + (area.height - placed) / 2,
        width,
        height,
    };
    frame.render_widget(Clear, box_area);

    let message = if !state.flights_available {
        // The HUD says the same: a failed snapshot is not an empty one.
        Some(Span::styled(
            "unavailable: the server did not answer",
            Style::default().fg(t.time),
        ))
    } else if flights.is_empty() {
        Some(Span::styled(
            "nothing in flight",
            Style::default().fg(t.dim),
        ))
    } else {
        None
    };
    match message {
        Some(message) => frame.render_widget(Paragraph::new(message).block(block), box_area),
        None => frame.render_widget(
            flights_table(t, &flights[..shown], &columns, &state.aliases).block(block),
            box_area,
        ),
    }
}

/// Dashboard left showing either side of the dialog, so it reads as one.
const FLIGHTS_GUTTER: u16 = 2;
/// The rows the dialog is placed as though it had, however few it has.
const FLIGHTS_SETTLED: u16 = 8;
/// A model name and a route most traffic fits (`POST /v1/messages`): the
/// dialog keeps its width from one request to the next, and only a longer
/// name widens it, as far as the cap and the terminal allow.
const FLIGHTS_MODEL: (u16, u16) = (16, 28);
const FLIGHTS_ROUTE: (u16, u16) = (17, 40);

/// Column widths and horizontal padding for the in-flight table.
struct FlightColumns {
    model: u16,
    down: u16,
    side_padding: u16,
    roomy: bool,
    route: Option<u16>,
}

impl FlightColumns {
    /// The most of the table that fits on screen, sized to what it holds. The
    /// columns are chosen at the narrowest names, so a long one arriving
    /// widens the dialog into the spare room rather than trading a column
    /// for it.
    fn fit(flights: &[FlightView], screen_width: u16, aliases: &ModelAliases) -> Self {
        let longest = |text: fn(&FlightView) -> String| {
            flights
                .iter()
                .map(|flight| display_width(&text(flight)))
                .max()
                .unwrap_or(0)
                .min(u16::MAX as usize) as u16
        };
        let mut room = screen_width.saturating_sub(2 * FLIGHTS_GUTTER);
        let mut columns = Self {
            model: FLIGHTS_MODEL.0,
            down: 7,
            side_padding: 1,
            roomy: true,
            route: Some(FLIGHTS_ROUTE.0),
        };
        if columns.width() > room {
            columns.roomy = false;
        }
        if columns.width() > room {
            columns.route = None;
            columns.model = 10;
        }
        if columns.width() > room {
            // At the dashboard minimum, keep the full phase and both timers.
            // Reclaim unused bytes-column space and margins for the model.
            columns.model = 5;
            columns.down = longest(|flight| human(flight.received)).clamp(4, 7);
            room = screen_width;
            if columns.width() > room {
                columns.side_padding = 0;
            }
        }
        let mut spare = room.saturating_sub(columns.width());
        let grow = (flights
            .iter()
            .map(|flight| display_width(display(aliases, flight_name(flight))))
            .max()
            .unwrap_or(0)
            .min(u16::MAX as usize) as u16)
            .min(FLIGHTS_MODEL.1)
            .saturating_sub(columns.model)
            .min(spare);
        columns.model += grow;
        spare -= grow;
        if let Some(route) = &mut columns.route {
            *route += longest(flight_route)
                .min(FLIGHTS_ROUTE.1)
                .saturating_sub(*route)
                .min(spare);
        }
        columns
    }

    fn widths(&self) -> Vec<u16> {
        let mut widths = vec![self.model, 12, 7, self.down];
        if self.roomy {
            widths.extend([4, 7]); // code, ttfb
        }
        widths.push(7); // idle
        if self.roomy {
            widths.push(5); // retry
        }
        widths.extend(self.route);
        widths
    }

    /// Across the whole dialog: the columns, a space between each, and a
    /// border and padding on either side.
    fn width(&self) -> u16 {
        let widths = self.widths();
        widths.iter().sum::<u16>() + widths.len() as u16 - 1 + 2 * (1 + self.side_padding)
    }
}

/// The rows of the dialog, in the columns it has room for.
fn flights_table(
    t: &Theme,
    flights: &[FlightView],
    columns: &FlightColumns,
    aliases: &ModelAliases,
) -> Table<'static> {
    let roomy = columns.roomy;
    let mut headers = vec![
        Cell::from("model"),
        Cell::from("phase"),
        number("age"),
        number("down"),
    ];
    if roomy {
        headers.extend([number("code"), number("ttfb")]);
    }
    headers.push(number("idle"));
    if roomy {
        headers.push(number("retry"));
    }
    if columns.route.is_some() {
        headers.push(Cell::from("route"));
    }
    let widths: Vec<Constraint> = columns
        .widths()
        .into_iter()
        .map(Constraint::Length)
        .collect();
    let rows = flights.iter().map(|flight| {
        let (phase, shade) = flight_phase(t, flight);
        let mut cells = vec![
            Cell::from(Span::styled(
                clipped(display(aliases, flight_name(flight)), columns.model),
                Style::default().fg(t.model),
            )),
            Cell::from(Span::styled(phase, Style::default().fg(shade))),
            number(human_time(flight.age)),
            number(human(flight.received)),
        ];
        if roomy {
            cells.extend([
                number(
                    flight
                        .status
                        .map(|status| status.to_string())
                        .unwrap_or_else(|| "-".to_string()),
                ),
                number(
                    flight
                        .ttfb
                        .map(human_time)
                        .unwrap_or_else(|| "-".to_string()),
                ),
            ]);
        }
        cells.push(number(human_time(flight.idle)));
        if roomy {
            cells.push(number(flight.retries.to_string()));
        }
        if let Some(width) = columns.route {
            cells.push(Cell::from(clipped(&flight_route(flight), width)));
        }
        Row::new(cells)
    });
    Table::new(rows, widths)
        .header(Row::new(headers).style(Style::default().fg(t.dim)))
        .column_spacing(1)
}

// ----------------------------------------------------------------------- hud

fn uptime(seconds: u64) -> String {
    format!(
        "{:02}:{:02}:{:02}",
        seconds / 3600,
        (seconds % 3600) / 60,
        seconds % 60
    )
}

/// `-76%` for a raw/wire pair, or a dash before any traffic. The percentage
/// alone: the multiplier beside it says the same thing twice, and the raw and
/// wire sizes it came from are always on the line already.
///
/// It truncates exactly as the stderr log line's does, so the same request
/// never reads `-99%` in the log and `-100%` here.
fn ratio(raw: u64, wire: u64) -> String {
    format_ratio(saved_percent(raw, wire))
}

fn saved_percent(raw: u64, wire: u64) -> Option<u128> {
    (raw > 0 && wire > 0).then(|| u128::from(raw.saturating_sub(wire)) * 100 / u128::from(raw))
}

fn format_ratio(percent: Option<u128>) -> String {
    percent.map_or_else(|| "-".to_string(), |n| format!("-{n}%"))
}

/// Older consoles report raw and wire bytes only. Even then, zero wire
/// bytes is enough to know that no upload saved anything.
fn upload_savings(raw: u64, wire: u64, unsent: u64) -> String {
    let sent = if wire == 0 {
        0
    } else {
        raw.saturating_sub(unsent)
    };
    format!(
        "{} ({})",
        human(sent.saturating_sub(wire)),
        ratio(sent, wire)
    )
}

/// `part` as a whole percentage of `whole`, `92%`: truncated like `ratio`, so
/// it never rounds up to a 100% the counts do not reach. `None` when there is
/// no whole to take a share of.
fn share(part: u64, whole: u64) -> Option<String> {
    (whole > 0).then(|| format!("{}%", u128::from(part.min(whole)) * 100 / u128::from(whole)))
}

fn stat<'a>(t: &Theme, label: &'a str, value: String, shade: Color) -> Vec<Span<'a>> {
    vec![
        Span::styled(label, Style::default().fg(t.dim)),
        Span::raw(" "),
        Span::styled(value, Style::default().fg(shade)),
        Span::raw("  "),
    ]
}

fn hud<'a>(state: &State, header: &'a Header) -> Paragraph<'a> {
    let t = state.theme;
    let totals = &state.totals;

    let mut title = vec![
        Span::styled(" portway ", t.title()),
        Span::raw("  "),
        Span::raw(header.listen.clone()),
        Span::raw("  "),
    ];
    let up = state
        .remote
        .as_ref()
        .map(|remote| {
            remote.uptime
                + if remote.connected {
                    remote.sampled.elapsed().as_secs_f64()
                } else {
                    0.0
                }
        })
        .map(|up| up as u64)
        .unwrap_or_else(|| {
            state
                .coverage
                .unwrap_or_else(|| state.started.elapsed())
                .as_secs()
        });
    title.extend(stat(t, "up", uptime(up), t.text));
    // A window cannot see the compressor this process never asked for; the
    // slot says what it is instead: how wide the window it reads is.
    if let Some(remote) = &state.remote {
        title.extend(stat(
            t,
            "remote",
            remote.message.clone(),
            if remote.connected { t.good } else { t.time },
        ));
        title.extend(stat(t, "coding", remote.coding.clone(), t.text));
    } else {
        match header.watching {
            Some(span) => title.extend(stat(t, "watching", logfmt::span(span), t.text)),
            None => title.extend(stat(t, "coding", header.coding.clone(), t.text)),
        }
    }
    title.extend(stat(t, "upstreams", state.models.len().to_string(), t.text));

    let reuse = if state.seen > 0 {
        format!(
            "{}%",
            u128::from(state.reused.min(state.seen)) * 100 / u128::from(state.seen)
        )
    } else {
        "-".to_string()
    };
    let heading = Style::new().fg(t.text).add_modifier(Modifier::BOLD);
    let mut requests = vec![Span::styled(" REQUESTS ", heading)];
    requests.extend(stat(t, "total", totals.requests.to_string(), t.text));
    if state.flights_available {
        requests.extend(stat(
            t,
            "live",
            totals.in_flight.to_string(),
            if totals.in_flight > 0 { t.good } else { t.dim },
        ));
        // The one thing about the flights that cannot wait for `f`: something
        // stopped moving. It goes between the count and the gap after it.
        if let Some((alarm, shade)) = flight_alarm(t, &state.flights) {
            requests.insert(
                requests.len() - 1,
                Span::styled(format!(" ({alarm})"), Style::default().fg(shade)),
            );
        }
    } else {
        requests.push(Span::styled(
            "in flight unavailable  ",
            Style::default().fg(t.time),
        ));
    }
    requests.extend(stat(t, "2xx", state.ok.to_string(), t.text));
    requests.extend(stat(
        t,
        "4xx",
        state.client_errors.to_string(),
        if state.client_errors > 0 {
            t.time
        } else {
            t.dim
        },
    ));
    requests.extend(stat(
        t,
        "5xx",
        state.server_errors.to_string(),
        if state.server_errors > 0 {
            t.bad
        } else {
            t.dim
        },
    ));
    requests.extend(stat(t, "cut", state.truncated.to_string(), t.dim));
    requests.extend(stat(t, "aborts", totals.aborts.to_string(), t.dim));
    requests.extend(stat(
        t,
        "up-err",
        totals.upstream_errors.to_string(),
        if totals.upstream_errors > 0 {
            t.bad
        } else {
            t.dim
        },
    ));
    requests.extend(stat(t, "reuse", reuse, t.text));

    let mut upload = vec![Span::styled(" UPLOAD   ", heading)];
    upload.extend(stat(t, "raw", human(totals.body_bytes), t.text));
    upload.extend(stat(t, "wire", human(totals.wire_bytes), t.text));
    upload.extend(stat(
        t,
        "saved",
        upload_savings(
            totals.body_bytes,
            totals.wire_bytes,
            totals.unsent_body_bytes,
        ),
        t.good,
    ));
    upload.extend(stat(
        t,
        "encoded",
        format!("{}/{}", totals.encoded, totals.requests),
        t.text,
    ));
    upload.extend(stat(
        t,
        "415-retry",
        totals.retried_identity.to_string(),
        if totals.retried_identity > 0 {
            t.time
        } else {
            t.dim
        },
    ));

    let mut download = vec![Span::styled(" DOWNLOAD ", heading)];
    download.extend(stat(t, "wire", human(totals.down_wire_bytes), t.text));
    download.extend(stat(
        t,
        "decoded",
        format!(
            "{} ({})",
            human(totals.down_bytes),
            ratio(totals.down_bytes, totals.down_wire_bytes)
        ),
        t.text,
    ));
    // The hop's own saving, next to the upstream leg's: the same shape the
    // upload row uses, and the decoded size it came out of is the stat beside
    // it. Hidden until a response actually went out encoded.
    if totals.agent_bytes > 0 {
        download.extend(stat(
            t,
            "agent",
            format!(
                "{} ({})",
                human(totals.agent_bytes),
                ratio(totals.down_bytes, totals.agent_bytes)
            ),
            t.good,
        ));
    }
    download.extend(stat(t, "idle conns", totals.idle_conns.to_string(), t.text));

    let quantile = |samples: &_, q, remote: Option<f64>| {
        (if state.remote.is_some() {
            remote
        } else {
            percentile(samples, q)
        })
        .map(human_time)
        .unwrap_or_else(|| "-".to_string())
    };
    let mut latency = vec![Span::styled(" LATENCY  ", heading)];
    latency.extend(stat(
        t,
        "ttfb p50/p95",
        format!(
            "{} / {}",
            quantile(
                &state.ttfb,
                0.5,
                state.remote.as_ref().and_then(|r| r.latency.ttfb.p50)
            ),
            quantile(
                &state.ttfb,
                0.95,
                state.remote.as_ref().and_then(|r| r.latency.ttfb.p95)
            )
        ),
        t.text,
    ));
    latency.extend(stat(
        t,
        "upload p50/p95",
        format!(
            "{} / {}",
            quantile(
                &state.upload,
                0.5,
                state.remote.as_ref().and_then(|r| r.latency.upload.p50)
            ),
            quantile(
                &state.upload,
                0.95,
                state.remote.as_ref().and_then(|r| r.latency.upload.p95)
            )
        ),
        t.text,
    ));
    latency.extend(stat(
        t,
        "handshake avg",
        (match &state.remote {
            Some(remote) => remote.latency.handshake_mean,
            None => mean(&state.handshake),
        })
        .map(human_time)
        .unwrap_or_else(|| "-".to_string()),
        t.text,
    ));

    Paragraph::new(vec![
        Line::from(title),
        Line::from(requests),
        Line::from(upload),
        Line::from(download),
        Line::from(latency),
    ])
}

// -------------------------------------------------------------------- models

fn coding_span(t: &Theme, coding: Coding, dict: bool) -> Span<'static> {
    let color = if coding == Coding::None {
        t.dim
    } else {
        t.text
    };
    Span::styled(
        board::coding_label(coding, dict),
        Style::default().fg(color),
    )
}

/// Below this the table sheds columns rather than letting every one of them
/// shrink until the model names are unreadable.
const ROOMY_TABLE: u16 = 114;
const STATUS_TABLE: u16 = 146;

/// The upstream table's byte columns, drawn right-aligned.
const SIZE_COLUMNS: [&str; 5] = ["raw", "wire", "saved", "down", "↓ saved"];

fn models_table(state: &State, width: u16) -> Table<'_> {
    let t = state.theme;
    let roomy = width >= ROOMY_TABLE;
    let show_status = width >= STATUS_TABLE;
    let mut names = vec!["upstream", "coding", "reqs", "live", "raw", "wire", "saved"];
    if roomy {
        names.extend(["down", "↓ saved", "idle", "err", "abort"]);
    }
    if show_status {
        names.push("compression status");
    }
    // Sizes are right-aligned, headings with them: a column of them is read
    // by its last digit, as the usage table's money is.
    let header = Row::new(names.into_iter().map(|name| {
        if SIZE_COLUMNS.contains(&name) {
            number(name)
        } else {
            Cell::from(name)
        }
    }))
    .style(Style::default().fg(t.dim));

    let models = state.recent_models();
    let title = format!("recent upstreams · {}/{}", models.len(), state.models.len());
    // A right-aligned cell clips the most significant digits first. Size the
    // columns from the largest total, including uploads over 9999.9MB.
    let largest = models
        .iter()
        .map(|row| {
            let upload = row.view.body_bytes.max(row.view.wire_bytes);
            if roomy {
                upload.max(row.view.down_bytes)
            } else {
                upload
            }
        })
        .max()
        .unwrap_or(0);
    let size = (human(largest).len() as u16).max(8);
    let rows = models.into_iter().map(|row| {
        let view = &row.view;
        let errors = view.upstream_errors;
        let mut cells = vec![
            Cell::from(display(&state.aliases, &row.name).to_owned()),
            Cell::from(coding_span(t, view.coding, view.dict)),
            Cell::from(view.requests.to_string()),
            Cell::from(Span::styled(
                if state.flights_available {
                    view.in_flight.to_string()
                } else {
                    "-".to_string()
                },
                Style::default().fg(if state.flights_available && view.in_flight > 0 {
                    t.good
                } else {
                    t.dim
                }),
            )),
            number(human(view.body_bytes)),
            number(human(view.wire_bytes)),
            // The saving with the ratio it came out of, as the HUD's upload
            // row prints it: `879KB (-96%)`.
            number(Span::styled(
                upload_savings(view.body_bytes, view.wire_bytes, view.unsent_body_bytes),
                Style::default().fg(t.good),
            )),
        ];
        if roomy {
            cells.extend([
                number(human(view.down_bytes)),
                number(Span::styled(
                    human(view.down_saved_bytes().max(0) as u64),
                    Style::default().fg(t.good),
                )),
                Cell::from(view.idle_conns.to_string()),
                Cell::from(Span::styled(
                    errors.to_string(),
                    Style::default().fg(if errors > 0 { t.bad } else { t.dim }),
                )),
                Cell::from(Span::styled(
                    view.client_aborts.to_string(),
                    Style::default().fg(t.dim),
                )),
            ]);
        }
        if show_status {
            cells.push(Cell::from(Span::styled(
                state
                    .remote
                    .as_ref()
                    .and_then(|r| r.statuses.get(&row.name))
                    .cloned()
                    .unwrap_or_else(|| compression_status(view)),
                Style::default().fg(t.time),
            )));
        }
        Row::new(cells)
    });

    // The saving includes a seven-cell suffix, e.g. " (-96%)".
    let mut widths = vec![20, 8, 6, 4, size, size, size + 7];
    if roomy {
        widths.extend([size, size, 5, 4, 5]);
    }
    if show_status {
        widths.push(30);
    }
    // Leave the upstream name the room after borders, padding and gaps.
    let fixed = widths[1..].iter().sum::<u16>() + 4 + widths.len() as u16 - 1;
    widths[0] = width.saturating_sub(fixed).clamp(10, 20);
    Table::new(rows, widths.into_iter().map(Constraint::Length))
        .header(header)
        .column_spacing(1)
        .block(
            Block::bordered()
                .border_type(BorderType::Rounded)
                .title_top(Line::styled(format!(" {title} "), t.title()))
                .border_style(Style::default().fg(t.border))
                .padding(Padding::horizontal(1)),
        )
}

// ------------------------------------------------------------- usage screen

/// Where a model name, the token columns and the money columns all fit.
const USAGE_ROOMY: u16 = 126;
/// A border, a header row, one model and the total: below this the screen has
/// nothing left to say. The compact tier below `USAGE_ROOMY` needs 78 columns
/// for borders, padding, the 20-column label, and the 6 numeric columns.
const USAGE_MIN_WIDTH: u16 = 78;
const USAGE_MIN_HEIGHT: u16 = 6;

/// `u`: the day, per model, out of the database.
///
/// This is the one screen that reads the record rather than the counters, so
/// it is also the only place the two can be held against each other — and the
/// only one that can answer for a day that started before the dashboard did.
fn usage_screen(frame: &mut Frame, state: &State, area: Rect) {
    let t = state.theme;
    let Some(table) = &state.usage else {
        let reason = state
            .usage_error
            .as_deref()
            .unwrap_or("no counts have been read");
        let shade = if state.usage_loading { t.dim } else { t.bad };
        frame.render_widget(
            Paragraph::new(reason)
                .style(Style::default().fg(shade))
                .alignment(Alignment::Center),
            area,
        );
        return;
    };
    if area.width < USAGE_MIN_WIDTH || area.height < USAGE_MIN_HEIGHT {
        frame.render_widget(
            Paragraph::new("too small")
                .style(Style::default().fg(t.bad))
                .alignment(Alignment::Center),
            area,
        );
        return;
    }

    // Both ends carry their date: a window that is over ends at a midnight,
    // and `00:00:00` alone would not say which one. Today begins at its first
    // request rather than at midnight.
    let title = state
        .remote
        .as_ref()
        .and_then(|r| r.usage_title.clone())
        .unwrap_or_else(|| {
            format!(
                "usage — {} .. {}",
                logfmt::datetime(table.starts(state.usage_range)),
                logfmt::datetime(table.until)
            )
        });
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .title_top(titled(t, &title))
        .border_style(Style::default().fg(t.border))
        .padding(Padding::horizontal(1));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    // Keep the range selector visible; scroll the table, total and notes as
    // one document without materializing an unbounded offscreen buffer.
    let selector = Rect::new(inner.x, inner.y, inner.width, 1);
    let viewport = Rect::new(inner.x, inner.y + 1, inner.width, inner.height - 1);
    frame.render_widget(Paragraph::new(usage_ranges(state)), selector);
    let notes = usage_notes(t, table, &state.aliases, viewport.width as usize);
    let table_height = table.rows.len() + 2;
    let content_height = table_height + 1 + notes.len();
    let vh = viewport.height as usize;
    let max_scroll = content_height.saturating_sub(vh);
    let offset = state.usage_scroll.get().min(max_scroll);
    state.usage_scroll.set(offset);
    state.usage_scroll_max.set(max_scroll);
    state.usage_page_height.set(vh.max(1));

    if offset < table_height {
        let vis_end = (offset + vh).min(table_height);
        let vis_h = (vis_end - offset) as u16;
        let table_area = Rect::new(viewport.x, viewport.y, viewport.width, vis_h);
        if table.is_empty() {
            if offset == 0 {
                frame.render_widget(
                    Paragraph::new(Line::from(Span::styled(
                        " no usage recorded in this window",
                        Style::default().fg(t.dim),
                    ))),
                    table_area,
                );
            }
        } else {
            frame.render_widget(
                usage_table_slice(state, table, area.width, viewport.width, offset, vis_end),
                table_area,
            );
        }
    }
    let notes_start = table_height + 1;
    if offset + vh > notes_start {
        let skip = offset.saturating_sub(notes_start);
        let screen_y = notes_start.saturating_sub(offset) as u16;
        let vis_h = viewport.height.saturating_sub(screen_y);
        if vis_h > 0 && skip < notes.len() {
            let visible_notes: Vec<Line<'static>> =
                notes.into_iter().skip(skip).take(vis_h as usize).collect();
            frame.render_widget(
                Paragraph::new(visible_notes),
                Rect::new(viewport.x, viewport.y + screen_y, viewport.width, vis_h),
            );
        }
    }
    if max_scroll > 0 {
        let hint = format!(
            " ↑↓/jk scroll · PgUp/PgDn · Home/End · {}/{} ",
            offset + 1,
            max_scroll + 1
        );
        frame.render_widget(
            Paragraph::new(hint)
                .style(Style::default().fg(t.dim))
                .alignment(Alignment::Right),
            Rect::new(area.x + 1, area.bottom() - 1, area.width - 2, 1),
        );
    }

    if state.usage_rates {
        let lines = cost_lines(
            t,
            table,
            &state.aliases,
            area.width.min(92).saturating_sub(2),
        );
        let height = lines
            .len()
            .min(area.height.saturating_sub(2) as usize)
            .max(1);
        let max_scroll = lines.len().saturating_sub(height);
        let offset = state.costs_scroll.get().min(max_scroll);
        state.costs_scroll.set(offset);
        state.costs_scroll_max.set(max_scroll);
        state.costs_page_height.set(height);
        popup(
            t,
            frame,
            area,
            if max_scroll > 0 {
                "costs · ↑↓ / PgUp/PgDn scroll · esc close"
            } else {
                "costs"
            },
            lines.into_iter().skip(offset).take(height).collect(),
        );
    }
}

/// `18.43` as a column reads it: more decimals the smaller the number, because
/// a day of cached context can come to less than a cent and `0.00` says
/// nothing at all.
fn dollars(amount: f64) -> String {
    if !amount.is_finite() {
        return "-".to_string();
    }
    let sign = if amount < 0.0 { "-" } else { "" };
    let amount = amount.abs();
    if amount == 0.0 {
        "$0".to_string()
    } else if amount >= 1.0 {
        format!("{sign}${amount:.2}")
    } else if amount >= 0.01 {
        format!("{sign}${amount:.3}")
    } else {
        format!("{sign}${amount:.4}")
    }
}

/// The usage label column's width when every label fits in it, as it did
/// before a label could carry a tier.
const USAGE_LABEL: u16 = 20;

/// The label column of the usage tables: as wide as the longest label shown
/// — a model and its tier can outgrow `USAGE_LABEL` — but never narrower than
/// `USAGE_LABEL`, and never wider than `most` unless that is narrower still.
fn label_width(table: &spend::Table, most: u16, aliases: &ModelAliases) -> u16 {
    let longest = table
        .rows
        .iter()
        .map(|row| {
            display_width(&spend::label(
                display(aliases, &row.model),
                row.tier.as_deref(),
            ))
        })
        .max()
        .unwrap_or(0)
        .min(u16::MAX as usize);
    (longest as u16).clamp(USAGE_LABEL, most.max(USAGE_LABEL))
}

#[derive(Clone, Copy)]
struct UsageColumns {
    written: bool,
    hit: bool,
    costs: bool,
}

/// `room` is the width the table is drawn in; the numbers keep their columns
/// and the label takes what they leave, up to what it needs. Only rows in
/// `start..end` (where `0` is the header and `rows.len() + 1` is the total)
/// are materialized so scrolling stays O(viewport).
fn usage_table_slice(
    state: &State,
    table: &spend::Table,
    width: u16,
    room: u16,
    start: usize,
    end: usize,
) -> Table<'static> {
    let t = state.theme;
    let aliases = &state.aliases;
    let columns = UsageColumns {
        written: state.usage_written,
        // At 78–84 columns the cache hit rate fits in the space freed by writes.
        hit: !state.usage_written || width >= 85,
        costs: width >= USAGE_ROOMY,
    };
    let mut numbers = vec![("reqs", 5), ("prompt", 9), ("cached", 9)];
    if columns.written {
        numbers.push(("written", 7));
    }
    if columns.hit {
        numbers.push(("hit", 6));
    }
    numbers.push(("output", 9));
    if columns.costs {
        numbers.extend([("in$", 9), ("read$", 9), ("write$", 9), ("out$", 9)]);
    }
    numbers.push(("total$", 9));
    // Every heading but the first sits over a right-aligned column, so it is
    // drawn the same way: a heading that hangs off the left edge of its column
    // reads as belonging to the one before it.
    let mut header = vec![Cell::from("model")];
    header.extend(numbers.iter().map(|&(name, _)| number(name)));

    let row_start = start.saturating_sub(1);
    let row_end = end.saturating_sub(1);
    let mut rows: Vec<Row> = Vec::with_capacity(row_end.saturating_sub(row_start));
    for idx in row_start..row_end {
        if let Some(model) = table.rows.get(idx) {
            rows.push(usage_row(t, model, columns, false, aliases));
        } else if idx == table.rows.len() {
            rows.push(usage_row(t, &table.total, columns, true, aliases));
        }
    }

    // One space between every pair of columns, the label's included.
    let taken: u16 = numbers.iter().map(|&(_, width)| width + 1).sum();
    let label = label_width(table, room.saturating_sub(taken), aliases);
    let widths = std::iter::once(label)
        .chain(numbers.into_iter().map(|(_, width)| width))
        .map(Constraint::Length)
        .collect::<Vec<_>>();
    let widget = Table::new(rows, widths).column_spacing(1);
    if start == 0 {
        widget.header(Row::new(header).style(Style::default().fg(t.dim)))
    } else {
        widget
    }
}

/// The window selector, drawn above the table: what is being measured, with
/// the one in force reversed and the arrows that move it spelled out.
fn usage_ranges(state: &State) -> Line<'static> {
    let t = state.theme;
    let mut spans = vec![Span::raw(" ")];
    for (at, range) in spend::Range::ALL.into_iter().enumerate() {
        if at > 0 {
            spans.push(Span::styled(" · ", Style::default().fg(t.dim)));
        }
        if range == state.usage_range {
            spans.push(Span::styled(format!(" {} ", range.label()), t.chosen()));
        } else {
            spans.push(Span::styled(range.label(), Style::default().fg(t.dim)));
        }
    }
    spans.push(Span::styled(
        "   ←→ window · p costs · w writes",
        Style::default().fg(t.dim),
    ));
    Line::from(spans)
}

/// Input, cache reads, cache writes and output costs, followed by the
/// reported lifetime components. Unpriced models keep their token counts.
fn cost_lines(
    t: &Theme,
    table: &spend::Table,
    aliases: &ModelAliases,
    room: u16,
) -> Vec<Line<'static>> {
    let width = label_width(table, room.saturating_sub(47), aliases) as usize;
    let mut lines = vec![Line::from(Span::styled(
        " cost by source",
        Style::default().fg(t.accent),
    ))];
    lines.push(Line::from(Span::styled(
        format!(
            " {:<width$}{:>9}{:>9}{:>9}{:>9}{:>10}",
            "model", "input", "read", "write", "output", "total$"
        ),
        Style::default().fg(t.dim),
    )));
    for (row, total) in table
        .rows
        .iter()
        .map(|r| (r, false))
        .chain(std::iter::once((&table.total, true)))
    {
        let label = if total {
            "total".to_string()
        } else {
            spend::label(display(aliases, &row.model), row.tier.as_deref())
        };
        let mut spans = vec![Span::styled(
            format!(" {}", pad_right(&label, width)),
            usage_label_style(t, total),
        )];
        let padded = |span: Span<'static>, width: usize| {
            Span::styled(format!("{:>width$}", span.content), span.style)
        };
        spans.extend(charge_parts(t, row.charge).map(|part| padded(part, 9)));
        spans.push(padded(usage_total(t, row.cost(), "-"), 10));
        let mut line = Line::from(spans);
        lines.push(if total {
            // Extend the background to the popup's right edge.
            line.push_span(" ".repeat(usize::from(room).saturating_sub(line.width())));
            line.style(Style::new().bg(t.surface).add_modifier(Modifier::BOLD))
        } else {
            line
        });
        let c = row.charge.unwrap_or_default();
        // The total's money covers the priced rows alone, so its lifetime
        // lines count only their tokens: a count beside a sum it is not in
        // would read as a rate.
        let counted: Vec<&spend::Row> = if total && row.charge.is_some() {
            table.rows.iter().filter(|r| r.charge.is_some()).collect()
        } else {
            vec![row]
        };
        let count = |part: fn(&spend::Row) -> u64| counted.iter().map(|r| part(r)).sum::<u64>();
        let periods = [
            ("5m", count(|r| r.cache_write_5m), c.cache_write_5m),
            ("1h", count(|r| r.cache_write_1h), c.cache_write_1h),
            ("30m", count(|r| r.cache_write_30m), c.cache_write_30m),
            ("12h", count(|r| r.cache_write_12h), c.cache_write_12h),
        ];
        let known: u64 = periods.iter().map(|(_, n, _)| n).sum();
        let known_cost: f64 = periods.iter().map(|(_, _, cost)| cost).sum();
        for (ttl, tokens, cost) in periods.into_iter().chain(std::iter::once((
            "unknown TTL",
            count(|r| r.cache_write).saturating_sub(known),
            (c.cache_write - known_cost).max(0.0),
        ))) {
            if tokens > 0 {
                lines.push(Line::from(Span::styled(
                    format!(
                        "   write {ttl}: {} tokens · {}",
                        human_count(tokens),
                        if row.charge.is_some() {
                            dollars(cost)
                        } else {
                            "unpriced".into()
                        }
                    ),
                    Style::default().fg(t.dim),
                )));
            }
        }
    }
    lines.push(Line::from(Span::styled(
        " p / esc close",
        Style::default().fg(t.dim),
    )));
    lines
}

fn usage_label_style(t: &Theme, total: bool) -> Style {
    Style::new()
        .fg(if total { t.good } else { t.usage.model })
        .add_modifier(Modifier::BOLD)
}

/// The wide table and the costs popup use the same order and colors.
fn charge_parts(t: &Theme, charge: Option<spend::Charge>) -> [Span<'static>; 4] {
    let part = |amount: Option<f64>, color| match amount {
        Some(value) if value.is_finite() => {
            Span::styled(dollars(value), if value == 0.0 { t.dim } else { color })
        }
        _ => Span::styled("-", t.dim),
    };
    [
        part(charge.map(|c| c.input), t.usage.input),
        part(charge.map(|c| c.cache_read), t.usage.read),
        part(charge.map(|c| c.cache_write), t.usage.write),
        part(charge.map(|c| c.output), t.usage.output),
    ]
}

fn usage_total(t: &Theme, cost: Option<f64>, missing: &'static str) -> Span<'static> {
    match cost {
        Some(value) => Span::styled(
            dollars(value),
            Style::new().fg(t.good).add_modifier(Modifier::BOLD),
        ),
        None => Span::styled(missing, t.dim),
    }
}

/// One line of the usage table. `total` is the same row with the day's pooled
/// counts in it, drawn bold — the columns are identical on purpose.
fn usage_row(
    t: &Theme,
    model: &spend::Row,
    columns: UsageColumns,
    total: bool,
    aliases: &ModelAliases,
) -> Row<'static> {
    let tokens = |count: u64, color| {
        number(Span::styled(
            human_count(count),
            if count == 0 { t.dim } else { color },
        ))
    };
    let mut cells = vec![
        Cell::from(Span::styled(
            if total {
                model.label()
            } else {
                spend::label(display(aliases, &model.model), model.tier.as_deref())
            },
            usage_label_style(t, total),
        )),
        number(model.requests.to_string()),
        tokens(model.prompt, t.usage.input),
        if model.unreported == model.requests && model.requests > 0 && !total {
            // A dash distinguishes missing cache detail from a reported zero.
            number(Span::styled("-", t.dim))
        } else {
            tokens(model.cached, t.usage.read)
        },
    ];
    if columns.written {
        cells.push(
            if model.write_unreported == model.requests && model.requests > 0 {
                number(Span::styled("-", t.dim))
            } else {
                tokens(model.cache_write, t.usage.write)
            },
        );
    }
    if columns.hit {
        cells.push(number(hit_span(t, model.hit_rate())));
    }
    cells.push(tokens(model.completion, t.usage.output));
    if columns.costs {
        cells.extend(charge_parts(t, model.charge).map(number));
    }
    cells.push(number(usage_total(t, model.cost(), "unpriced")));
    let row = Row::new(cells);
    if total {
        row.style(Style::new().bg(t.raised).add_modifier(Modifier::BOLD))
    } else {
        row
    }
}

/// A numeric cell, right-aligned: a column of counts and money is read by its
/// last digit, and neither has a fixed width.
fn number<'a>(content: impl Into<Text<'a>>) -> Cell<'a> {
    let mut text: Text<'a> = content.into();
    text.alignment = Some(Alignment::Right);
    Cell::from(text)
}

/// Highlight cache hits once half the context is served from the cache.
fn hit_span(t: &Theme, rate: Option<f64>) -> Span<'static> {
    match rate {
        Some(rate) => Span::styled(
            format!("{:.1}%", rate * 100.0),
            Style::default().fg(if rate >= 0.5 { t.good } else { t.time }),
        ),
        None => Span::styled("n/a", Style::default().fg(t.dim)),
    }
}

/// What the numbers above are not: written under them, in the order a reader
/// would ask. A screen full of money has to say whose money, and which part of
/// it is a floor.
fn usage_notes(
    t: &Theme,
    table: &spend::Table,
    aliases: &ModelAliases,
    width: usize,
) -> Vec<Line<'static>> {
    let limit = width.saturating_sub(1).max(20);
    let mut notes: Vec<Line<'static>> = spend::notes_named(table, |row| {
        spend::label(display(aliases, &row.model), row.tier.as_deref())
    })
    .into_iter()
    .flat_map(|text| wrap_note(&text, limit))
    .map(|text| note(t, text))
    .collect();
    notes.push(Line::from(vec![
        Span::styled(" u / esc", Style::default().fg(t.accent)),
        Span::styled(
            format!(
                "  back to the dashboard · re-read every {}s",
                USAGE_REFRESH.as_secs()
            ),
            Style::default().fg(t.dim),
        ),
    ]));
    notes
}

fn wrap_note(text: &str, limit: usize) -> Vec<String> {
    if display_width(text) <= limit {
        return vec![text.to_string()];
    }
    let mut lines = Vec::new();
    let mut current = String::new();
    let mut used = 0usize;
    for word in text.split_whitespace() {
        let w = display_width(word);
        if !current.is_empty() && used + 1 + w > limit {
            lines.push(std::mem::take(&mut current));
            used = 0;
        }
        if !current.is_empty() {
            current.push(' ');
            used += 1;
        }
        current.push_str(word);
        used += w;
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

fn note(t: &Theme, text: String) -> Line<'static> {
    Line::from(Span::styled(format!(" {text}"), Style::default().fg(t.dim)))
}

// -------------------------------------------------------------------- charts

fn titled<'a>(t: &Theme, text: &'a str) -> Line<'a> {
    Line::from(vec![
        Span::raw(" "),
        Span::styled(text, t.title()),
        Span::raw(" "),
    ])
}

fn draw_charts(frame: &mut Frame, state: &State, area: Rect, mode: Charts) {
    let t = state.theme;
    let (bars_area, traffic_area) = match mode {
        Charts::SideBySide => {
            let split =
                Layout::horizontal([Constraint::Percentage(55), Constraint::Min(30)]).split(area);
            (Some(split[0]), Some(split[1]))
        }
        Charts::Stacked => {
            let split = Layout::vertical([
                Constraint::Length(CHART_HEIGHT),
                Constraint::Length(CHART_HEIGHT),
            ])
            .split(area);
            (Some(split[0]), Some(split[1]))
        }
        Charts::TrafficOnly => (None, Some(area)),
    };

    // One column per turn: the body the agent sent, and what was left of it
    // after the compressor.
    if let Some(bars_area) = bars_area {
        let shown = bars_area.width.saturating_sub(2) as usize;
        let samples: Vec<(u64, u64)> = state.bars.iter().rev().take(shown).rev().copied().collect();
        let window: (u64, u64) = samples
            .iter()
            .filter(|(_, wire)| *wire > 0)
            .fold((0, 0), |sum, (raw, wire)| {
                (sum.0.saturating_add(*raw), sum.1.saturating_add(*wire))
            });
        let legend = Line::from(vec![
            Span::styled(" raw ", Style::default().fg(t.dim)),
            Span::styled("█", Style::default().fg(t.raw)),
            Span::styled(" wire ", Style::default().fg(t.dim)),
            Span::styled("█", Style::default().fg(t.wire)),
            Span::styled(
                format!(" {} turns · {} ", samples.len(), ratio(window.0, window.1)),
                Style::default().fg(t.dim),
            ),
        ]);
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .title_top(titled(t, "request body / turn"))
            .title_bottom(legend.right_aligned())
            .border_style(Style::default().fg(t.border));
        let inner = block.inner(bars_area);
        frame.render_widget(block, bars_area);
        frame.render_widget(TwoToneBars::new(&samples, t.raw, t.wire), inner);
    }

    // Socket throughput.
    let Some(traffic_area) = traffic_area else {
        return;
    };
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .title_top(titled(t, "socket bytes/s"))
        .title_bottom(
            Line::from(Span::styled(
                format!(" {}s buckets · peak ", state.scale),
                Style::default().fg(t.dim),
            ))
            .right_aligned(),
        )
        .border_style(Style::default().fg(t.border));
    let inner = block.inner(traffic_area);
    frame.render_widget(block, traffic_area);
    if inner.width <= LABEL + 4 || inner.height < 2 {
        return;
    }

    let series = state
        .traffic
        .series(state.scale, (inner.width - LABEL) as usize);
    let halves =
        Layout::vertical([Constraint::Percentage(50), Constraint::Percentage(50)]).split(inner);
    for (half, data, arrow, shade) in [
        (halves[0], &series.up, "↑ up  ", t.wire),
        (halves[1], &series.down, "↓ down", t.raw),
    ] {
        let peak = data.iter().copied().max().unwrap_or(0);
        let columns =
            Layout::horizontal([Constraint::Length(LABEL), Constraint::Min(4)]).split(half);
        // On the baseline the bars grow from, not the top of the half, so the
        // empty rows are where the tall bars will be.
        let label = Rect {
            y: columns[0].bottom() - 1,
            height: 1,
            ..columns[0]
        };
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(arrow, Style::default().fg(t.text)),
                Span::styled(format!(" {:>7}", human(peak)), Style::default().fg(t.dim)),
            ])),
            label,
        );
        frame.render_widget(
            Sparkline::default()
                .data(data.clone())
                .style(Style::default().fg(shade)),
            columns[1],
        );
    }
}

// -------------------------------------------------------------------- events

/// Cell widths of a request line. A number sits right-aligned in a width its
/// formatter fills at the top of its range, so its units stack; the rare
/// value past that range widens its own line and no other.
const TIME_WIDTH: usize = 8;
const STATUS_WIDTH: usize = 4;
/// `1023KB`; an upload of 100MB or more is the overflow.
const SIZE_WIDTH: usize = 6;
const RATIO_WIDTH: usize = 4;
/// `999ms`: an upload reaches whole seconds only on a slow link.
const UPLOAD_WIDTH: usize = 5;
/// `59.99s`; a minute or more is the overflow.
const DURATION_WIDTH: usize = 6;
/// `12.5K`, and the `~` of an estimate beside a rate below that.
const RATE_WIDTH: usize = 5;
/// `18.2K`.
const COUNT_WIDTH: usize = 5;
const CACHED_WIDTH: usize = 6;
const WRITTEN_WIDTH: usize = 7;

/// A pair is `raw→wire`: two sizes and the arrow glued between them.
const PAIR_WIDTH: usize = SIZE_WIDTH + 1 + SIZE_WIDTH;
const UPLOAD_GROUP: usize = PAIR_WIDTH + 1 + RATIO_WIDTH + 1 + UPLOAD_WIDTH;
const DOWN_GROUP: usize = PAIR_WIDTH + 1 + RATIO_WIDTH + 1 + DURATION_WIDTH;
const COUNT_PAIR: usize = COUNT_WIDTH + 1 + COUNT_WIDTH;

/// How wide a name may make its column before it is clipped instead. The
/// floor is the header's own word.
const EVENT_MODEL: (u16, u16) = (5, 28);
const EVENT_ROUTE: (u16, u16) = (5, 32);

/// What a line calls its request: the model the turn named, or the upstream
/// of a request that named none.
fn event_model<'a>(aliases: &'a ModelAliases, record: &'a RequestRecord) -> &'a str {
    if !record.model.is_empty() {
        display(aliases, &record.model)
    } else if record.upstream.is_empty() {
        "-"
    } else {
        display(aliases, &record.upstream)
    }
}

/// The widths the two name columns need for these lines, within their bounds.
fn event_widths<'a>(
    records: impl Iterator<Item = &'a RequestRecord>,
    aliases: &ModelAliases,
) -> EventWidths {
    let mut widths = EventWidths {
        model: EVENT_MODEL.0,
        route: EVENT_ROUTE.0,
    };
    let bounded = |text: &str, cap: u16| display_width(text).min(cap as usize) as u16;
    for record in records {
        widths.model = widths
            .model
            .max(bounded(event_model(aliases, record), EVENT_MODEL.1));
        let (route, _) = board::route(&record.method, &record.path);
        widths.route = widths.route.max(bounded(&route, EVENT_ROUTE.1));
    }
    widths
}

#[derive(Clone, Copy)]
enum Align {
    Left,
    Right,
}

/// A line built cell by cell, each padded to its column's width so the same
/// field starts in the same place on every line. A column that is turned off
/// is not placed at all, which closes its gap; a field one request lacks is
/// placed blank, which keeps the ones after it where they belong.
///
/// Padding is owed rather than written: it reaches the line only when
/// something is drawn after it, so a line ends at its last value.
#[derive(Default)]
struct Cells {
    spans: Vec<Span<'static>>,
    /// Number of enabled measurement groups, including those with no data.
    groups: usize,
    /// Blank cells due in front of the next thing drawn.
    owed: usize,
    /// Whether a cell has been placed, so the next one is separated from it.
    placed: bool,
    /// Set by whatever took the separator's place.
    held: bool,
}

impl Cells {
    /// Add room between measurements without separating the parts of a
    /// transfer or moving the cut marker. The header uses the same gaps.
    fn start_column(&mut self, column: Column, extra: usize) {
        if matches!(
            column,
            Column::Sizes | Column::Ttfb | Column::Down | Column::Decode | Column::Tokens
        ) {
            if self.groups > 0 {
                self.owed += extra;
            }
            self.groups += 1;
        }
    }

    fn separate(&mut self) {
        if self.placed && !std::mem::take(&mut self.held) {
            self.owed += 1;
        }
        self.placed = true;
    }

    fn draw(&mut self, spans: impl IntoIterator<Item = Span<'static>>) {
        if self.owed > 0 {
            self.spans
                .push(Span::raw(" ".repeat(std::mem::take(&mut self.owed))));
        }
        self.spans.extend(spans);
    }

    /// One cell `width` columns wide, a space after the last. Content wider
    /// than the cell is drawn whole.
    fn put(&mut self, spans: Vec<Span<'static>>, width: usize, align: Align) {
        self.separate();
        let pad = width.saturating_sub(spans.iter().map(Span::width).sum());
        if spans.is_empty() {
            self.owed += pad;
            return;
        }
        match align {
            Align::Left => {
                self.draw(spans);
                self.owed = pad;
            }
            Align::Right => {
                self.owed += pad;
                self.draw(spans);
            }
        }
    }

    fn cell(
        &mut self,
        text: impl Into<String>,
        style: impl Into<Style>,
        width: usize,
        align: Align,
    ) {
        self.put(vec![Span::styled(text.into(), style)], width, align);
    }

    /// Highlight savings only when the displayed percentage is nonzero.
    fn saving(&mut self, t: &Theme, raw: u64, wire: u64) {
        let percent = saved_percent(raw, wire);
        let shade = if percent.unwrap_or(0) > 0 {
            t.events.saving
        } else {
            t.dim
        };
        self.cell(format_ratio(percent), shade, RATIO_WIDTH, Align::Right);
    }

    /// The cell of a field this request has no value for.
    fn blank(&mut self, width: usize) {
        self.put(Vec::new(), width, Align::Left);
    }

    /// Room left blank straight after the last cell, with no separator of its
    /// own: the half of a pair that is not there.
    fn skip(&mut self, width: usize) {
        self.owed += width;
    }

    /// A one-cell mark glued to both neighbours: the `→` of a pair.
    fn glue(&mut self, text: &'static str, shade: Color) {
        self.draw([Span::styled(text, Style::default().fg(shade))]);
        self.held = true;
    }

    /// The one cell between two fields, which is the separator itself unless
    /// there is something to say in it: the `✂` of a cut relay. That keeps a
    /// marked line exactly as wide as an unmarked one.
    fn mark(&mut self, mark: Option<(&'static str, Color)>) {
        match mark {
            Some((text, shade)) => self.glue(text, shade),
            None => self.owed += 1,
        }
        self.placed = true;
        self.held = true;
    }

    fn line(self) -> Line<'static> {
        Line::from(self.spans)
    }
}

/// The words over the columns, dim, placed by the same cells the lines are so
/// each sits over its field. A group of cells has one word: `upload` covers
/// the pair, its ratio and its time.
fn events_header(t: &Theme, columns: Columns, widths: EventWidths, extra: usize) -> Cells {
    let mut line = Cells::default();
    for column in COLUMNS
        .into_iter()
        .filter(|column| columns.contains(*column))
    {
        line.start_column(column, extra);
        match column {
            Column::Time => line.cell("time", t.dim, TIME_WIDTH, Align::Left),
            Column::Status => line.cell("code", t.dim, STATUS_WIDTH, Align::Right),
            Column::Cut => line.mark(None),
            Column::Model => line.cell("model", t.dim, widths.model as usize, Align::Left),
            Column::Route => line.cell("route", t.dim, widths.route as usize + 1, Align::Left),
            Column::Sizes => line.cell("upload", t.dim, UPLOAD_GROUP, Align::Left),
            Column::Ttfb => line.cell("ttfb", t.dim, DURATION_WIDTH, Align::Right),
            Column::Down => line.cell("download", t.dim, DOWN_GROUP, Align::Left),
            Column::Decode => line.cell("tok/s", t.dim, RATE_WIDTH, Align::Right),
            Column::Tokens => {
                line.cell("tokens", t.dim, COUNT_PAIR, Align::Left);
                line.cell("cached", t.dim, CACHED_WIDTH, Align::Right);
                line.cell("written", t.dim, WRITTEN_WIDTH, Align::Right);
            }
        }
    }
    line
}

/// Measure the compact header, including the reserved cells after a final
/// left-aligned label. Share at most two extra spaces per gap on wider panes.
fn event_spacing(header: &Cells, room: usize) -> usize {
    let occupied = header.spans.iter().map(Span::width).sum::<usize>() + header.owed;
    room.saturating_sub(occupied)
        .checked_div(header.groups.saturating_sub(1))
        .unwrap_or(0)
        .min(2)
}

fn request_line(
    t: &Theme,
    record: &RequestRecord,
    columns: Columns,
    widths: EventWidths,
    extra: usize,
    aliases: &ModelAliases,
) -> Line<'static> {
    // Keep the model column consistent when the code is hidden. Only use
    // an actual model for the warning if neither time nor route is visible.
    let status_column = [Column::Status, Column::Time, Column::Route, Column::Model]
        .into_iter()
        .find(|&column| columns.contains(column));
    let shade = |column, normal| match record.status {
        400..=499 if status_column == Some(column) => t.time,
        500.. if status_column == Some(column) => t.bad,
        _ => normal,
    };
    let colors = &t.events;
    let mut line = Cells::default();
    for column in COLUMNS
        .into_iter()
        .filter(|column| columns.contains(*column))
    {
        line.start_column(column, extra);
        match column {
            Column::Time => line.cell(
                record.stamp.clone(),
                shade(column, t.dim),
                TIME_WIDTH,
                Align::Left,
            ),
            Column::Status => line.cell(
                record.status.to_string(),
                shade(column, t.dim),
                STATUS_WIDTH,
                Align::Right,
            ),
            // The relay ended before the upstream body did. Nothing to say
            // about one that finished, which is what the space it takes would
            // have said anyway.
            Column::Cut => line.mark((!record.complete).then_some(("✂", t.time))),
            // An upstream is a fallback label, even on a failed request.
            Column::Model => line.cell(
                clipped(event_model(aliases, record), widths.model),
                if record.model.is_empty() {
                    Style::new().fg(t.dim)
                } else {
                    Style::new()
                        .fg(shade(column, colors.model))
                        .add_modifier(Modifier::BOLD)
                },
                widths.model as usize,
                Align::Left,
            ),
            // The route reads abbreviated — `POST ../messages` — so the line
            // still names where the request went without re-spelling the
            // mount and the `/v1/` trunk every line; anything an agent's turns
            // do not share keeps its full path. The query and
            // the full method/path live in the detail popup — which is also
            // where `POST /v1/completions` is told apart from its chat
            // sibling, whose tail the abbreviation happens to match.
            Column::Route => {
                let (shown, _) = board::route(&record.method, &record.path);
                let mut spans = vec![Span::styled(
                    clipped(&shown, widths.route),
                    Style::default().fg(shade(column, t.dim)),
                )];
                // Every turn rides a pooled connection, so reuse needs no
                // announcing — a line without the mark is a reused one. A
                // fresh dial costs latency and says so with the mark alone;
                // how much it cost is the detail popup's business. `.` because
                // it is ASCII — one byte, one cell in every terminal, unlike
                // `●`/`•` (East Asian ambiguous width). The column keeps a
                // cell for it past the longest route.
                if record.handshake().is_some() {
                    spans.push(Span::styled(".", Style::default().fg(t.text)));
                }
                line.put(spans, widths.route as usize + 1, Align::Left);
            }
            Column::Sizes => {
                if record.body_len == 0 {
                    line.blank(UPLOAD_GROUP);
                    continue;
                }
                line.cell(human(record.body_len), colors.raw, SIZE_WIDTH, Align::Right);
                line.glue("→", t.dim);
                line.cell(
                    human(record.wire_len),
                    colors.wire,
                    SIZE_WIDTH,
                    Align::Right,
                );
                // zstd can round up on incompressible input; the ratio never
                // claims a negative saving.
                if record.coding != Coding::None {
                    line.saving(t, record.body_len, record.wire_len);
                } else {
                    line.blank(RATIO_WIDTH);
                }
                match record.upload {
                    Some(upload) => line.cell(
                        human_time(upload),
                        colors.duration,
                        UPLOAD_WIDTH,
                        Align::Right,
                    ),
                    None => line.blank(UPLOAD_WIDTH),
                }
            }
            Column::Ttfb => line.cell(
                human_time(record.ttfb),
                colors.ttfb,
                DURATION_WIDTH,
                Align::Right,
            ),
            Column::Down => {
                line.cell(human(record.received), colors.raw, SIZE_WIDTH, Align::Right);
                // The answer and what it crossed a hop as: the same pair the
                // upload column shows, spaced the same way. The upstream hop
                // first, since behind a receiver that is where the download is
                // saved; the agent leg when only it was coded. An identity
                // answer keeps the single size it always had.
                if let Some(wire) = down_wire(record) {
                    line.glue("→", t.dim);
                    line.cell(human(wire), colors.wire, SIZE_WIDTH, Align::Right);
                    line.saving(t, record.received, wire);
                } else {
                    line.skip(1 + SIZE_WIDTH);
                    line.blank(RATIO_WIDTH);
                }
                match record.download {
                    Some(download) => line.cell(
                        human_time(download),
                        colors.duration,
                        DURATION_WIDTH,
                        Align::Right,
                    ),
                    None => line.blank(DURATION_WIDTH),
                }
            }
            Column::Decode => match board::decode_rate(record) {
                // An estimate is dim and says so with its `~`.
                Some(rate) if rate.approx => line.cell(
                    format!("~{}", human_tok_rate(rate.tok_s)),
                    t.dim,
                    RATE_WIDTH,
                    Align::Right,
                ),
                Some(rate) => line.cell(
                    human_tok_rate(rate.tok_s),
                    colors.rate,
                    RATE_WIDTH,
                    Align::Right,
                ),
                None => line.blank(RATE_WIDTH),
            },
            // `in→out`, the same pair the compression columns read, then what
            // the prefix cache did for the prompt, each under its own word:
            // the details the popup has room for are left to the popup.
            Column::Tokens => {
                let Some(usage) = record.usage else {
                    line.blank(COUNT_PAIR + 1 + CACHED_WIDTH + 1 + WRITTEN_WIDTH);
                    continue;
                };
                line.cell(human_count(usage.prompt), t.text, COUNT_WIDTH, Align::Right);
                line.glue("→", t.dim);
                line.cell(
                    human_count(usage.completion),
                    t.text,
                    COUNT_WIDTH,
                    Align::Right,
                );
                // The share of the prompt a prefix cache read instead of
                // prefilling: 99% says at a glance what 91.1K of 91.2K leaves
                // to arithmetic. The popup keeps the exact count. An engine
                // that reported counts without the breakdown gets none at all.
                match usage.cached.and_then(|count| share(count, usage.prompt)) {
                    Some(cached) => line.cell(cached, t.dim, CACHED_WIDTH, Align::Right),
                    None => line.blank(CACHED_WIDTH),
                }
                // Anthropic reports a zero on every turn that wrote nothing;
                // the popup keeps that zero, the line drops it.
                match usage.cache_write.filter(|&n| n > 0) {
                    Some(written) => {
                        line.cell(human_count(written), t.dim, WRITTEN_WIDTH, Align::Right)
                    }
                    None => line.blank(WRITTEN_WIDTH),
                }
            }
        }
    }
    line.line()
}

fn log_line(t: &Theme, stamp: &str, level: Level, message: &str) -> Line<'static> {
    let shade = match level {
        Level::Info => t.text,
        Level::Warning => t.time,
        Level::Error => t.bad,
    };
    let mut spans = vec![
        Span::styled(stamp.to_string(), Style::default().fg(t.dim)),
        Span::raw(" "),
    ];
    if level >= Level::Warning {
        spans.push(Span::styled(
            format!("{} ", level.name()),
            Style::default().fg(shade),
        ));
    }
    spans.push(Span::styled(
        message.to_string(),
        Style::default().fg(shade),
    ));
    Line::from(spans)
}

fn events(state: &State, width: u16) -> Paragraph<'static> {
    let t = state.theme;
    let visible = state.visible();
    // Sized to the names on screen and never narrower than a frame before, so
    // lines scrolling past do not shift the columns back and forth.
    let widths = state.event_widths.get().grown(event_widths(
        visible.iter().filter_map(|(entry, _)| match entry {
            Entry::Request(record) => Some(record.as_ref()),
            Entry::Log { .. } => None,
        }),
        &state.aliases,
    ));
    state.event_widths.set(widths);
    let room = usize::from(width.saturating_sub(2));
    let compact = events_header(t, state.columns, widths, 0);
    let extra = event_spacing(&compact, room);
    let mut lines = Vec::with_capacity(visible.len() + 1);
    let mut layout = |header: Cells, extra| {
        lines.clear();
        lines.push(header.line());
        for &(entry, selected) in &visible {
            let line = match entry {
                Entry::Request(record) => {
                    let row = request_line(t, record, state.columns, widths, extra, &state.aliases);
                    // Long times or large sizes can exceed the header's budget.
                    if extra > 0 && row.width() > room {
                        return false;
                    }
                    row
                }
                Entry::Log {
                    stamp,
                    level,
                    message,
                } => log_line(t, stamp, *level, message),
            };
            lines.push(if selected {
                line.style(t.cursor())
            } else {
                line
            });
        }
        true
    };
    // Keep the header and every request aligned when reclaiming the gaps.
    if extra == 0 || !layout(events_header(t, state.columns, widths, extra), extra) {
        layout(compact, 0);
    }

    let position = if state.follow {
        Span::styled("FOLLOW", Style::default().fg(t.good))
    } else {
        let hidden = state.below();
        let suffix = if hidden > 0 {
            format!(" · {hidden} below")
        } else {
            String::new()
        };
        Span::styled(format!("PAUSED{suffix}"), Style::default().fg(t.time))
    };
    let status = Line::from(vec![
        Span::raw(" "),
        position,
        Span::styled(
            format!(
                " · {} lines · filter {}{} ",
                state.len(),
                match &state.filter {
                    crate::tui::state::Filter::Upstream(id) => display(&state.aliases, id),
                    _ => state.filter.label(),
                },
                if state.show_background { " +bg" } else { "" },
            ),
            Style::default().fg(t.dim),
        ),
    ]);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .title_top(titled(t, "events"))
        .border_style(Style::default().fg(t.border));
    // A narrow pane has no room for both titles.
    let block = if width > 60 {
        block.title_top(status.right_aligned())
    } else {
        block
    };
    Paragraph::new(lines).block(block)
}

fn footer(state: &State, width: u16) -> Paragraph<'static> {
    let t = state.theme;
    if let Some(remote) = &state.remote
        && !remote.connected
    {
        return Paragraph::new(format!(" q close · {}", remote.message))
            .style(Style::default().fg(t.time));
    }
    if state.confirm_quit {
        return Paragraph::new(Line::from(Span::styled(
            format!(
                " {} request(s) still streaming — press q again to cut them off, f to see them ",
                state.totals.in_flight
            ),
            Style::default().fg(t.bad).add_modifier(Modifier::BOLD),
        )));
    }
    let keys = [
        ("q", "quit"),
        ("↑↓/jk", "scroll"),
        ("g/G", "top/live"),
        ("↵", "detail"),
        ("f", "flights"),
        ("e", "trouble"),
        ("m", "upstream"),
        ("b", "bg"),
        ("u", "usage"),
        ("v", "charts"),
        ("t", "buckets"),
        ("c", "columns"),
        ("T", "theme"),
    ];
    let help = ("?", "keys");
    let chip_width = |(k, w): (&str, &str)| 1 + display_width(k) + 2 + 1 + display_width(w);
    let budget = (width as usize).saturating_sub(chip_width(help));
    // Each key a chip with its word after it, one space to the next: the
    // chip's own padding is what tells one hint from the next. Reserve room
    // for `? keys` so the help hint stays visible on narrow terminals.
    let mut spans = Vec::new();
    let mut used = 0usize;
    let push_chip = |spans: &mut Vec<Span<'static>>, key: &str, what: &str| {
        spans.push(Span::raw(" "));
        spans.push(Span::styled(format!(" {key} "), t.key()));
        spans.push(Span::styled(format!(" {what}"), Style::default().fg(t.dim)));
    };
    for (key, what) in keys {
        let need = chip_width((key, what));
        if used + need > budget {
            break;
        }
        push_chip(&mut spans, key, what);
        used += need;
    }
    push_chip(&mut spans, help.0, help.1);
    Paragraph::new(Line::from(spans))
}

/// The picker: every column, on or off, with the one under the cursor
/// reversed the way a selected line is.
fn column_lines(state: &State, height: u16) -> Vec<Line<'static>> {
    let t = state.theme;
    // Reserve the borders and key hint. Keep the selected column on screen.
    let rows = usize::from(height.saturating_sub(3));
    let first = (state.picker_at + 1).saturating_sub(rows);
    let mut lines: Vec<Line<'static>> = COLUMNS
        .into_iter()
        .enumerate()
        .skip(first)
        .take(rows)
        .map(|(at, column)| {
            let on = state.columns.contains(column);
            let line = Line::from(vec![
                Span::styled(
                    format!(" {} ", if on { '✓' } else { '·' }),
                    Style::default().fg(if on { t.good } else { t.dim }),
                ),
                Span::styled(
                    format!("{:<8}", column.name()),
                    if on {
                        Style::default().add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().fg(t.dim)
                    },
                ),
                Span::styled(column.note(), Style::default().fg(t.dim)),
            ]);
            if at == state.picker_at {
                line.style(t.raised_cursor())
            } else {
                line
            }
        })
        .collect();
    lines.push(Line::from(Span::styled(
        " space/↵ toggle · esc close (kept for the next run)",
        Style::default().fg(t.dim),
    )));
    lines
}

/// Preview a transfer on each palette's own background. The terminal's
/// default colors are only known when the terminal itself draws them.
fn theme_lines(state: &State, height: u16) -> Vec<Line<'static>> {
    let t = state.theme;
    let rows = usize::from(height.saturating_sub(3));
    let first = (state.themes_at + 1).saturating_sub(rows);
    let mut lines: Vec<Line<'static>> = theme::available()
        .into_iter()
        .enumerate()
        .skip(first)
        .take(rows)
        .map(|(at, theme)| {
            let selected = at == state.themes_at;
            let marker = if selected { '>' } else { ' ' };
            let mut spans = vec![Span::raw(format!("{marker} {:<17}", theme.name))];
            if theme.surface == Color::Reset {
                spans.push(Span::raw(" Use terminal colors"));
            } else {
                let sample = Style::new().bg(theme.surface);
                spans.extend([
                    Span::styled(" 485KB", sample.fg(theme.events.raw)),
                    Span::styled("→", sample.fg(theme.dim)),
                    Span::styled("  3KB ", sample.fg(theme.events.wire)),
                    Span::styled("-99%", sample.fg(theme.events.saving)),
                    Span::styled("  3ms ", sample.fg(theme.events.duration)),
                ]);
            }
            let line = Line::from(spans);
            if selected {
                line.style(t.raised_cursor())
            } else {
                line
            }
        })
        .collect();
    lines.push(Line::from(Span::styled(
        " ↑↓ preview    ↵ keep    esc cancel",
        Style::default().fg(t.dim),
    )));
    lines
}

// -------------------------------------------------------------------- popups

fn popup(t: &Theme, frame: &mut Frame, area: Rect, title: &str, lines: Vec<Line<'static>>) {
    let limit = match title {
        "theme" => 46,
        _ if title.starts_with("costs") => 92,
        _ => 72,
    };
    let width = area.width.min(limit.max(MIN_WIDTH));
    let height = (lines.len().min(u16::MAX as usize - 2) as u16 + 2).min(area.height);
    let box_area = Rect {
        x: area.x + (area.width - width) / 2,
        y: area.y + (area.height - height) / 2,
        width,
        height,
    };
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .title_top(titled(t, title))
        .border_style(Style::default().fg(t.accent))
        .style(Style::default().fg(t.text).bg(t.raised));
    frame.render_widget(Clear, box_area);
    frame.render_widget(Paragraph::new(lines).block(block), box_area);
}

fn field(t: &Theme, name: &str, value: String) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!(" {name:<16}"), Style::default().fg(t.dim)),
        Span::raw(value),
    ])
}

fn detail_lines(t: &Theme, record: &RequestRecord, aliases: &ModelAliases) -> Vec<Line<'static>> {
    let optional = |value: Option<f64>| {
        value
            .map(human_time)
            .unwrap_or_else(|| "not measured".to_string())
    };
    let mut lines = vec![
        field(t, "when", record.stamp.clone()),
        field(t, "upstream", record.upstream.clone()),
        field(
            t,
            "model",
            spend::label(
                shown_model(display(aliases, &record.model)),
                record.tier.as_deref(),
            ),
        ),
        field(
            t,
            "request",
            format!("{} {} -> {}", record.method, record.path, record.status),
        ),
        field(
            t,
            "connection",
            match record.handshake() {
                None => "reused from the pool".to_string(),
                Some(total) => format!(
                    "dialed in {} (dns {}, tcp {}, tls {})",
                    human_time(total),
                    optional(record.dns),
                    optional(record.tcp),
                    optional(record.tls),
                ),
            },
        ),
        field(
            t,
            "upload",
            format!(
                "{} -> {} ({}, {})",
                human(record.body_len),
                human(record.wire_len),
                record.coding.name().unwrap_or("identity"),
                ratio(record.body_len, record.wire_len),
            ),
        ),
        field(t, "upload acked in", optional(record.upload)),
        field(t, "ttfb", human_time(record.ttfb)),
        field(
            t,
            "download",
            format!(
                "{} on the wire -> {} decoded ({}{}){}",
                human(record.received_wire),
                human(record.received),
                record.upstream_encoding,
                // The upload field's `(coding, -N%)`, for the upstream hop.
                if record.upstream_encoding == "identity" {
                    String::new()
                } else {
                    format!(", {}", ratio(record.received, record.received_wire))
                },
                match record.received_agent {
                    agent if agent > 0 && agent != record.received => format!(
                        " -> {} sent to the agent ({})",
                        human(agent),
                        ratio(record.received, agent)
                    ),
                    _ => String::new(),
                },
            ),
        ),
        field(t, "download took", optional(record.download)),
        field(t, "longest gap", optional(record.max_gap)),
        field(
            t,
            "tokens",
            match record.usage {
                None => "not reported".to_string(),
                Some(usage) => format!(
                    "{} in{} -> {} out{}",
                    usage.prompt,
                    usage
                        .cached
                        .map(|cached| format!(" ({cached} cached)"))
                        .unwrap_or_default(),
                    usage.completion,
                    usage
                        .reasoning
                        .map(|reasoning| format!(" ({reasoning} reasoning)"))
                        .unwrap_or_default(),
                ),
            },
        ),
        field(
            t,
            "decode",
            board::decode_rate(record)
                .map(|rate| {
                    if rate.approx {
                        let stream = record
                            .stream_timing
                            .expect("an approximate rate has stream timing");
                        let span = if stream.span < 0.001 {
                            "<1ms".to_owned()
                        } else {
                            human_time(stream.span)
                        };
                        if stream.chunks > 0 {
                            format!(
                                "~{} tok/s (estimate; {span}, {} chunks)",
                                human_tok_rate(rate.tok_s),
                                stream.chunks
                            )
                        } else {
                            format!("~{} tok/s (estimate; {span})", human_tok_rate(rate.tok_s))
                        }
                    } else {
                        format!("{} tok/s", human_tok_rate(rate.tok_s))
                    }
                })
                .unwrap_or_else(|| "not measured".to_string()),
        ),
        field(
            t,
            "cache writes",
            record
                .usage
                .and_then(crate::request_log::write_tokens)
                .unwrap_or_else(|| "not reported".into()),
        ),
        field(
            t,
            "ended",
            if record.complete {
                "upstream body finished".to_string()
            } else {
                "cut short (agent abort, error or read timeout)".to_string()
            },
        ),
    ];
    if display(aliases, &record.model) != record.model {
        lines.insert(3, field(t, "model ID", record.model.clone()));
    }
    lines
}

fn help_lines(t: &Theme) -> Vec<Line<'static>> {
    [
        ("q / ctrl-c", "quit (confirms while a stream is live)"),
        ("j / ↓ / k / ↑", "move the cursor, wheel scrolls too"),
        ("PgDn / Space / PgUp", "move by a page"),
        ("g / Home / G / End", "oldest line / back to following"),
        ("Enter", "details of the highlighted request"),
        ("f", "requests in flight, live"),
        ("e", "only 4xx/5xx, cut streams and warnings"),
        ("m", "cycle the upstream filter"),
        ("b", "show or hide background requests and aborts"),
        ("u", "tokens and cost per model, by window"),
        ("v", "show or hide the charts"),
        ("t", "1s / 10s / 60s traffic buckets"),
        ("c", "choose what a request line shows"),
        ("T", "pick a color theme, kept for the next run"),
        ("Esc / ?", "close popup or return to following"),
    ]
    .into_iter()
    .map(|(key, what)| {
        Line::from(vec![
            Span::styled(format!(" {key:<20}"), Style::default().fg(t.accent)),
            Span::raw(what),
        ])
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::forwarder::{CompressionIssue, StatsView};
    use crate::telemetry::{Event, StreamTiming, TokenProgress};
    use crate::tui::theme::{TERMINAL, THEMES, WALNUT};
    use crate::usage::Usage;
    use crate::watch;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::{
        Event as TermEvent, KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind,
    };
    use std::sync::Arc;

    fn record(model: &str, status: u16) -> RequestRecord {
        RequestRecord {
            stamp: "23:41:02".to_string(),
            upstream: model.to_string(),
            model: model.to_string(),
            tier: None,
            method: http::Method::POST,
            path: "/v1/chat/completions".to_string(),
            status,
            dns: None,
            tcp: None,
            tls: None,
            body_len: 705_000,
            wire_len: 211_000,
            coding: Coding::Zstd,
            upload: Some(0.31),
            tcp_stats: None,
            ttfb: 17.44,
            received: 521,
            received_wire: 63,
            // No agent figure: the shared fixture predates the hop encoding, so
            // the header stays the shape every other test asserts.
            received_agent: 0,
            upstream_encoding: "gzip".to_string(),
            agent_encoding: None,
            download: Some(0.018),
            max_gap: None,
            stream_timing: None,
            complete: true,
            usage: None,
            flight: None,
        }
    }

    fn header() -> Header {
        Header {
            listen: "http://127.0.0.1:8787/v1".to_string(),
            coding: "zstd L9".to_string(),
            watching: None,
        }
    }

    #[test]
    fn attached_upstreams_group_models_and_keep_filter_matches() {
        let mut state = State::new();
        state.recorded = true;
        state.viewport = 10;
        for model in ["claude-one", "claude-two"] {
            let mut request = record(model, 200);
            request.upstream = "anthropic".into();
            state.push(Event::Request(Arc::new(request)));
        }
        state.tick_recorded(&watch::Window::default());
        assert_eq!(state.models.len(), 1);
        assert_eq!(state.models[0].name, "anthropic");
        assert_eq!(state.models[0].view.requests, 2);
        state.cycle_filter();
        state.cycle_filter();
        assert_eq!(state.filter.label(), "anthropic");
        assert_eq!(state.len(), 2);
        let text = screen(160, 30, &state);
        assert!(text.contains("claude-one") && text.contains("claude-two"));
    }

    fn screen(width: u16, height: u16, state: &State) -> String {
        screen_of(width, height, state, &header())
    }

    fn press(state: &mut State, code: KeyCode) -> crate::tui::Action {
        let key = KeyEvent::new(code, KeyModifiers::NONE);
        crate::tui::key_press_action(key, state, &crate::tui::Settings::default())
    }

    #[test]
    fn clipped_request_details_scroll_without_moving_the_event_cursor() {
        let mut state = State::new();
        for model in ["first", "second"] {
            state.push(Event::Request(Arc::new(record(model, 200))));
        }
        state.to_oldest();
        assert!(matches!(
            press(&mut state, KeyCode::Enter),
            crate::tui::Action::LayoutChanged
        ));
        let top = screen(80, 16, &state);
        assert!(top.contains("↑↓ scroll") && top.contains("when"), "{top}");
        press(&mut state, KeyCode::Down);
        let bottom = screen(80, 16, &state);
        assert!(
            bottom.contains("ended") && bottom.contains("upstream body finished"),
            "{bottom}"
        );
        assert_eq!(state.selected().unwrap().model, "first");

        let mouse = MouseEvent {
            kind: MouseEventKind::ScrollUp,
            column: 10,
            row: 8,
            modifiers: KeyModifiers::NONE,
        };
        crate::tui::apply(
            TermEvent::Mouse(mouse),
            &mut state,
            &crate::tui::Settings::default(),
        );
        assert_eq!(screen(80, 16, &state), top);
        press(&mut state, KeyCode::End);
        let tall = screen(80, 24, &state);
        assert!(
            tall.contains("when") && tall.contains("ended") && !tall.contains("↑↓ scroll"),
            "{tall}"
        );
        assert_eq!(screen(80, 16, &state), top);
        press(&mut state, KeyCode::End);
        press(&mut state, KeyCode::Esc);
        press(&mut state, KeyCode::Enter);
        assert_eq!(screen(80, 16, &state), top);
    }

    #[test]
    fn short_column_picker_keeps_the_last_column_toggle_visible() {
        let mut state = State::new();
        press(&mut state, KeyCode::Char('c'));
        for _ in 1..COLUMNS.len() {
            press(&mut state, KeyCode::Down);
        }
        let selected = screen(80, 11, &state);
        assert!(
            selected.contains("✓ tokens") && selected.contains("space/↵ toggle"),
            "{selected}"
        );
        press(&mut state, KeyCode::Char(' '));
        assert!(!state.columns.contains(Column::Tokens));
        let toggled = screen(80, 11, &state);
        assert!(toggled.contains("· tokens"), "{toggled}");
        for _ in 1..COLUMNS.len() {
            press(&mut state, KeyCode::Up);
        }
        assert!(screen(80, 11, &state).contains("✓ time"));
    }

    fn screen_of(width: u16, height: u16, state: &State, header: &Header) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| draw(frame, state, header)).unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .chunks(width as usize)
            .map(|row| {
                row.iter()
                    .map(|cell| cell.symbol())
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The in-flight dialog alone, cut out of the dashboard around it.
    fn dialog(screen: &str) -> String {
        let rows: Vec<Vec<char>> = screen.lines().map(|row| row.chars().collect()).collect();
        let (top, left) = rows
            .iter()
            .enumerate()
            .find_map(|(at, row)| {
                let text: String = row.iter().collect();
                let byte = text.find("╔ in flight")?;
                Some((at, text[..byte].chars().count()))
            })
            .unwrap_or_else(|| panic!("the dialog is not up:\n{screen}"));
        let right = left + rows[top][left..].iter().position(|c| *c == '╗').unwrap();
        let bottom = (top..rows.len())
            .find(|at| rows[*at].get(left) == Some(&'╚'))
            .unwrap();
        rows[top..=bottom]
            .iter()
            .map(|row| row[left..=right].iter().collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn live_requests_advance_and_leave_before_the_next_sample() {
        let mut config = crate::cli::Args::default().forwarder_config();
        config.telemetry = Arc::new(crate::telemetry::Telemetry::default());
        let router = crate::router::Router::build(
            &config,
            &[],
            &[("alpha".to_string(), "https://example.invalid".to_string())],
            None,
        )
        .unwrap();
        let registry = router.telemetry().flights();
        let flight = registry.begin(
            "alpha",
            "",
            &http::Method::POST,
            "/v1/messages?secret=hidden",
            100,
        );
        let mut state = State::new();
        state.flights_open = true;
        state.tick(&router);
        assert_eq!(state.flights.len(), 1);
        assert!(dialog(&screen(140, 30, &state)).contains("upload"));

        let clock = Arc::new(crate::clock::PhaseClock::new());
        clock.mark_upload_started();
        flight.attempt(&clock, 50, Coding::Zstd);
        clock.mark_upload_finished();
        state.tick(&router);
        assert_eq!(state.flights[0].phase, Phase::Prefill);
        assert!(dialog(&screen(140, 30, &state)).contains("prefill"));

        flight.responded(200, 0.5, 50, Coding::Zstd);
        flight.progress(2048, 1024, 2048);
        state.tick(&router);
        let out = dialog(&screen(140, 30, &state));
        for text in [
            "in flight · 1",
            "stream",
            "500ms",
            "2KB",
            "POST /v1/messages",
        ] {
            assert!(out.contains(text), "{out}");
        }
        assert!(!out.contains("secret"), "{out}");
        flight.progress(4096, 2048, 4096);
        state.tick(&router);
        assert!(dialog(&screen(140, 30, &state)).contains("4KB"));

        // An unrelated completion cannot remove the live row. The matching
        // record does, even when the 250ms sampling clock has not fired yet.
        state.push(Event::Request(Arc::new(record("other", 200))));
        assert_eq!(state.flights.len(), 1);
        registry.end(flight.id());
        let mut completed = record("alpha", 200);
        completed.flight = Some(flight.id());
        state.push(Event::Request(Arc::new(completed)));
        assert!(state.flights.is_empty());
        let out = dialog(&screen(140, 30, &state));
        assert!(out.contains("in flight · 0"), "{out}");
        assert!(out.contains("nothing in flight"), "{out}");
        assert!(!out.contains("POST /v1/messages"), "{out}");
        assert_eq!(state.len(), 2);
        state.tick(&router);
        assert!(state.flights.is_empty());

        // Cancellation has no completion record; the next sample removes it.
        let cancelled = registry.begin("alpha", "", &http::Method::GET, "/v1/models", 0);
        state.tick(&router);
        assert_eq!(state.flights.len(), 1);
        registry.end(cancelled.id());
        state.tick(&router);
        assert!(state.flights.is_empty());
    }

    /// Closed, the dialog costs the dashboard nothing: requests coming and
    /// going move no pane. Open, it lists the oldest first, as many as the
    /// terminal has rows for, and counts the rest.
    #[test]
    fn flights_wait_in_a_dialog_and_leave_the_layout_alone() {
        let registry = crate::flights::Flights::default();
        for index in 0..8 {
            registry.begin(
                &format!("live-{index}"),
                "",
                &http::Method::POST,
                "/v1/messages",
                100,
            );
        }
        let mut state = populated();
        // Everything under the HUD, whose clock and `live` count move anyway.
        let below_hud = |screen: String| {
            screen
                .lines()
                .skip(HUD_HEIGHT as usize)
                .map(str::to_string)
                .collect::<Vec<_>>()
        };
        let idle = below_hud(screen(140, 44, &state));
        state.flights = registry.views();
        state.totals.in_flight = state.flights.len() as u64;
        let busy = screen(140, 44, &state);
        assert!(busy.contains("live 8"), "{busy}");
        assert!(!busy.contains("live-0"), "{busy}");
        assert_eq!(below_hud(busy), idle);

        state.flights_open = true;
        for (width, height, shown) in [(140, 44, 8), (80, 24, 8), (44, 10, 3)] {
            let out = dialog(&screen(width, height, &state));
            if shown < 8 {
                assert!(
                    out.contains(&format!("in flight · 8 · +{} more", 8 - shown)),
                    "{out}"
                );
                assert!(!out.contains(&format!("live-{shown}")), "{out}");
            } else {
                assert!(out.contains("in flight · 8"), "{out}");
                assert!(!out.contains("more"), "{out}");
            }
            assert!(out.contains("live-0"), "{out}");
            assert!(out.contains(&format!("live-{}", shown - 1)), "{out}");
            assert!(out.contains("f / esc close"), "{out}");
        }
        // Open, it holds still too: a request arriving or leaving moves the
        // bottom border, not the title a reader is on.
        let title_row = |state: &State| {
            screen(140, 44, state)
                .lines()
                .position(|line| line.contains("╔ in flight"))
        };
        let full = title_row(&state);
        let all = std::mem::take(&mut state.flights);
        state.flights = all[..1].to_vec();
        assert_eq!(title_row(&state), full);
        state.flights.clear();
        assert_eq!(title_row(&state), full);
        state.flights = all;

        // The backdrop loses emphasis without losing content; the dialog
        // keeps its semantic colors, and closing it restores every cell.
        state.theme = &WALNUT;
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        state.flights_open = false;
        terminal
            .draw(|frame| draw(frame, &state, &header()))
            .unwrap();
        let dashboard = terminal.backend().buffer().clone();
        state.flights_open = true;
        terminal
            .draw(|frame| draw(frame, &state, &header()))
            .unwrap();
        let overlay = terminal.backend().buffer();
        let top = overlay
            .content()
            .iter()
            .position(|c| c.symbol() == "╔")
            .unwrap();
        let bottom = overlay
            .content()
            .iter()
            .position(|c| c.symbol() == "╝")
            .unwrap();
        for (index, cell) in overlay.content().iter().enumerate() {
            let inside = (top / 80..=bottom / 80).contains(&(index / 80))
                && (top % 80..=bottom % 80).contains(&(index % 80));
            if !inside {
                assert_eq!(cell.symbol(), dashboard.content()[index].symbol());
                assert_eq!(cell.fg, WALNUT.border);
                assert_eq!(cell.bg, WALNUT.surface);
                assert!(cell.modifier.is_empty());
            }
        }
        assert!(overlay.content().iter().any(|c| c.fg == WALNUT.model));
        assert_eq!(overlay.content()[top + 2].fg, WALNUT.accent);
        assert!(overlay.content()[top + 2].modifier.contains(Modifier::BOLD));
        state.flights_open = false;
        terminal
            .draw(|frame| draw(frame, &state, &header()))
            .unwrap();
        assert_eq!(terminal.backend().buffer(), &dashboard);
        state.flights_open = true;

        // Filters and scrolling are the event pane's; the flights ignore them.
        state.set_filter(crate::tui::state::Filter::Trouble);
        state.scroll(-1);
        assert!(dialog(&screen(80, 24, &state)).contains("live-0"));
        for (width, height) in [(1, 1), (44, 1), (44, 9), (44, 10), (44, 13), (200, 5)] {
            screen(width, height, &state);
        }
        state.tick_recorded(&watch::Window::default());
        assert!(state.flights.is_empty());
        assert!(dialog(&screen(140, 44, &state)).contains("nothing in flight"));
    }

    #[test]
    fn the_flights_dialog_fits_its_columns_and_sits_over_the_middle() {
        let registry = crate::flights::Flights::default();
        for index in 0..20 {
            registry.begin(
                &format!("live-{index}"),
                "",
                &http::Method::POST,
                "/v1/messages",
                100,
            );
        }
        let mut state = populated();
        state.flights_open = true;
        let all = registry.views();
        // Rows above the box, rows below it, and columns either side.
        let margins = |width: u16, height: u16, state: &State| {
            let screen = screen(width, height, state);
            let rows: Vec<&str> = screen.lines().collect();
            let top = rows
                .iter()
                .position(|row| row.contains("╔ in flight"))
                .unwrap();
            let out = dialog(&screen);
            let left = rows[top]
                .split("╔ in flight")
                .next()
                .unwrap()
                .chars()
                .count();
            let across = out.lines().next().unwrap().chars().count();
            let below = height as usize - top - out.lines().count();
            (top, below, left, width as usize - left - across)
        };

        // As wide as its columns, and no wider: the route ends at the border,
        // and a wide terminal gets dashboard either side, not a blank route.
        state.flights = all[..8].to_vec();
        let out = dialog(&screen(140, 44, &state));
        assert!(
            out.lines().nth(3).unwrap().ends_with("POST /v1/messages ║"),
            "{out}"
        );
        for (width, height) in [(140, 44), (100, 30), (80, 24)] {
            let (top, below, left, right) = margins(width, height, &state);
            assert!(left >= FLIGHTS_GUTTER as usize, "{width}x{height}");
            assert!(left.abs_diff(right) <= 1, "{width}x{height}");
            // Eight rows is as many as it is placed for: centred.
            assert!(top >= HUD_HEIGHT as usize, "{width}x{height}");
            assert!(top.abs_diff(below) <= 1, "{width}x{height}");
        }
        // Fewer keep the title where eight put it, a little above the middle;
        // more than that are centred as they come.
        let (eight, ..) = margins(140, 44, &state);
        state.flights.truncate(1);
        let (top, below, ..) = margins(140, 44, &state);
        assert_eq!(top, eight);
        assert!(top < below);
        state.flights = all.clone();
        let (top, below, ..) = margins(140, 44, &state);
        assert!(top < eight, "{top}");
        assert!(top.abs_diff(below) <= 1);

        // A long name widens it into the spare room, and one that still does
        // not fit says so rather than passing for a shorter route.
        state.flights = all[..1].to_vec();
        state.flights[0].model = "claude-haiku-4-5-20251001".to_string();
        state.flights[0].path = "/v1/messages/count_tokens".to_string();
        state.flights[0].idle = 72.5;
        state.flights[0].received = 100 * 1024 * 1024;
        for (width, route, extras) in [
            (44, false, false),
            (78, false, false),
            (79, true, false),
            (97, true, false),
            (98, true, true),
        ] {
            let out = dialog(&screen(width, 24, &state));
            let header = out.lines().nth(2).unwrap();
            assert!(header.contains("idle"), "{out}");
            assert!(out.contains("1m12.5s"), "{out}");
            assert!(out.contains("100.0MB"), "{out}");
            assert_eq!(header.contains("route"), route, "{out}");
            assert_eq!(out.contains("POST"), route, "{out}");
            assert_eq!(header.contains("ttfb"), extras, "{out}");
        }
        let out = dialog(&screen(140, 44, &state));
        assert!(out.contains("claude-haiku-4-5-20251001"), "{out}");
        assert!(out.contains("POST /v1/messages/count_tokens ║"), "{out}");
        let out = dialog(&screen(88, 24, &state));
        assert!(out.contains("claude-haiku-4-5-20251001"), "{out}");
        assert!(out.contains("POST /v1/message… ║"), "{out}");
        assert!(!out.contains("POST /v1/messages "), "{out}");
    }

    #[test]
    fn attached_live_counts_preserve_history_and_failures_clear_the_table() {
        let mut state = State::new();
        state.recorded = true;
        state.push(Event::Request(Arc::new(record("alpha", 200))));
        state.tick_recorded(&watch::Window::default());
        let bytes = state.totals.body_bytes;
        let registry = crate::flights::Flights::default();
        for _ in 0..205 {
            registry.begin("alpha", "", &http::Method::GET, "/v1/models", 0);
        }
        let bounded = registry.snapshot(crate::live::MAX_FLIGHTS);
        let mut snapshot = crate::live::Snapshot {
            model_aliases: None,
            version: crate::live::VERSION,
            instance: "a".repeat(32),
            listen: "127.0.0.1:8789".parse().unwrap(),
            total: bounded.total,
            upstreams: bounded.upstreams,
            flights: bounded.flights,
        };
        state.apply_live(Some(&snapshot));
        assert_eq!(state.totals.requests, 1);
        assert_eq!(state.totals.body_bytes, bytes);
        assert_eq!(state.models[0].view.in_flight, 205);
        let out = screen(140, 44, &state);
        assert!(out.contains("live 205"), "{out}");
        // The snapshot's count, not its capped list: 25 rows fit, and the
        // title owns up to the other 180.
        state.flights_open = true;
        let out = dialog(&screen(140, 44, &state));
        assert!(out.contains("in flight · 205 · +180 more"), "{out}");

        state.apply_live(None);
        assert!(state.flights.is_empty());
        assert_eq!(state.models[0].view.in_flight, 0);
        // A failed snapshot is not an empty one, in the dialog or the HUD.
        let out = dialog(&screen(44, 14, &state));
        assert!(
            out.contains("unavailable: the server did not answer"),
            "{out}"
        );
        assert!(!out.contains("nothing in flight"), "{out}");
        state.flights_open = false;
        assert!(screen(44, 14, &state).contains("in flight unavailable"));
        // Recorded events and filters keep working while the socket is down.
        state.push(Event::Request(Arc::new(record("alpha", 500))));
        state.tick_recorded(&watch::Window::default());
        state.apply_live(None);
        state.set_filter(crate::tui::state::Filter::Trouble);
        assert_eq!(state.totals.requests, 2);
        assert!(screen(140, 44, &state).contains("500"));

        snapshot.instance = "b".repeat(32);
        snapshot.total = 0;
        snapshot.upstreams.clear();
        snapshot.flights.clear();
        state.apply_live(Some(&snapshot));
        let out = screen(140, 44, &state);
        assert!(!out.contains("in flight unavailable"), "{out}");
        assert!(out.contains("live 0"), "{out}");
        assert_eq!(state.totals.requests, 2);
    }

    #[test]
    fn flights_flag_slow_prefill_and_stalled_streams_at_the_web_thresholds() {
        let registry = crate::flights::Flights::default();
        let flight = registry.begin("alpha", "", &http::Method::GET, "/v1/models", 0);
        let mut view = flight.view();
        view.age = 30.0;
        assert_eq!(flight_phase(&TERMINAL, &view).0, "prefill");
        view.age = 30.1;
        assert_eq!(flight_phase(&TERMINAL, &view).0, "slow prefill");
        let mut state = State::new();
        state.flights.push(view.clone());
        state.totals.in_flight = 1;
        state.flights_open = true;
        assert!(dialog(&screen(44, 14, &state)).contains("slow prefill"));
        // Closed, the dialog still gets the word out: the HUD says which
        // requests stopped moving beside the count they are part of.
        state.flights_open = false;
        let out = screen(44, 14, &state);
        assert!(out.contains("live 1 (1 slow)"), "{out}");
        let slow = view.clone();

        view.phase = Phase::Stream;
        view.idle = 60.0;
        assert_eq!(flight_phase(&TERMINAL, &view).0, "stream");
        state.flights = vec![view.clone()];
        assert!(!screen(44, 14, &state).contains("live 1 ("));
        view.idle = 60.1;
        assert_eq!(flight_phase(&TERMINAL, &view), ("stalled", TERMINAL.bad));
        state.flights = vec![view.clone()];
        state.flights_open = true;
        assert!(dialog(&screen(44, 14, &state)).contains("stalled"));
        state.flights_open = false;
        assert!(screen(44, 14, &state).contains("live 1 (1 stalled)"));

        state.flights = vec![view, slow];
        state.totals.in_flight = 2;
        assert!(screen(80, 24, &state).contains("live 2 (1 stalled, 1 slow)"));
    }

    /// The model table's header row, which is where the shed columns show.
    fn table_header(screen: &str) -> String {
        screen
            .lines()
            .find(|line| line.starts_with("│ upstream"))
            .unwrap_or_default()
            .trim_end_matches(['│', ' '])
            .to_string()
    }

    /// A request's line on its own: the name columns sized to it alone.
    fn request_line(
        t: &Theme,
        record: &RequestRecord,
        columns: Columns,
        aliases: &ModelAliases,
    ) -> Line<'static> {
        let widths = event_widths(std::iter::once(record), aliases);
        super::request_line(t, record, columns, widths, 0, aliases)
    }

    /// The decode cell alone and the shade it was drawn in, or nothing for a
    /// request with no rate to show.
    fn rate_cell(record: &RequestRecord) -> Option<(String, Option<Color>)> {
        request_line(
            &WALNUT,
            record,
            Columns::parse("decode").unwrap(),
            &ModelAliases::new(),
        )
        .spans
        .iter()
        .find(|span| !span.content.trim().is_empty())
        .map(|span| (span.content.to_string(), span.style.fg))
    }

    /// A line's spans glued back together, presentation stripped.
    fn text(line: &Line<'_>) -> String {
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }

    /// One popup field's value, whatever the column padding came out as.
    fn field_text(record: &RequestRecord, name: &str) -> String {
        detail_lines(&TERMINAL, record, &ModelAliases::new())
            .iter()
            .map(text)
            .find_map(|line| {
                let mut words = line.split_whitespace();
                (words.next() == Some(name)).then(|| words.collect::<Vec<_>>().join(" "))
            })
            .unwrap_or_else(|| panic!("no {name:?} field in the popup"))
    }

    /// The counts are a column like any other, and the popup is where the
    /// detail they are cut down to lives. An answer the engine said nothing
    /// about leaves the line exactly as it was.
    #[test]
    fn the_counts_the_engine_reported_ride_the_line_and_the_popup() {
        let quiet = record("model-zeta", 200);
        assert!(
            text(&request_line(
                &TERMINAL,
                &quiet,
                Columns::ALL,
                &ModelAliases::new()
            ))
            .ends_with(" -87%   18ms"),
            "a line ends at its last value, with no cell owed after it"
        );
        assert!(
            field_text(&quiet, "tokens") == "not reported",
            "the popup still says what happened"
        );

        let mut counted = record("model-zeta", 200);
        counted.usage = Some(Usage {
            prompt: 18_234,
            cached: Some(18_200),
            completion: 891,
            reasoning: Some(742),
            cache_write: None,
            cache_write_5m: None,
            cache_write_1h: None,
            cache_write_30m: None,
            cache_write_12h: None,
        });
        let line = text(&request_line(
            &TERMINAL,
            &counted,
            Columns::ALL,
            &ModelAliases::new(),
        ));
        assert!(line.ends_with("   18ms       18.2K→  891    99%"), "{line}");
        assert_eq!(
            field_text(&counted, "tokens"),
            "18234 in (18200 cached) -> 891 out (742 reasoning)"
        );

        // Counts reported without the cache breakdown draw both counts and no
        // share: there is nothing to take one of.
        let mut bare = counted.clone();
        bare.usage = Some(Usage {
            prompt: 18_234,
            cached: None,
            completion: 891,
            reasoning: None,
            cache_write: None,
            cache_write_5m: None,
            cache_write_1h: None,
            cache_write_30m: None,
            cache_write_12h: None,
        });
        let line = text(&request_line(
            &TERMINAL,
            &bare,
            Columns::ALL,
            &ModelAliases::new(),
        ));
        assert!(line.ends_with(" 18.2K→  891"), "{line}");

        // A write has the last cell; a reported zero is left to the popup.
        let mut wrote = counted.clone();
        for (written, tail) in [
            (12_000, " 18.2K→  891    99%   12.0K"),
            (0, " 18.2K→  891    99%"),
        ] {
            wrote.usage = counted.usage.map(|usage| Usage {
                cache_write: Some(written),
                ..usage
            });
            let line = text(&request_line(
                &TERMINAL,
                &wrote,
                Columns::ALL,
                &ModelAliases::new(),
            ));
            assert!(line.ends_with(tail), "{line}");
        }
        let popup: Vec<String> = detail_lines(&TERMINAL, &wrote, &ModelAliases::new())
            .iter()
            .map(text)
            .collect();
        assert!(
            popup
                .iter()
                .any(|line| line.trim_start().starts_with("cache writes")
                    && line.trim_end().ends_with(" 0")),
            "{popup:#?}"
        );
        // The shared fixture predates upstream stream timing.
        assert_eq!(field_text(&counted, "decode"), "not measured");

        // A streamed answer with measured token progress shows its exact
        // decode throughput on the line, in front of the counts, and in the
        // detail popup, and can also be shown without the wider tokens column.
        let mut streamed = counted.clone();
        streamed.stream_timing = Some(StreamTiming {
            span: 7.5,
            max_gap: 0.1,
            chunks: 10,
            token_progress: Some(TokenProgress {
                start_at: 0.0,
                start_tokens: 0,
                end_at: 7.5,
                end_tokens: 891,
            }),
        });
        let line = request_line(&TERMINAL, &streamed, Columns::ALL, &ModelAliases::new());
        let plain = text(&line);
        assert!(
            plain.ends_with("   18ms   119 18.2K→  891    99%"),
            "{plain}"
        );
        assert_eq!(
            rate_cell(&streamed),
            Some(("119".to_string(), Some(WALNUT.events.rate)))
        );
        assert_eq!(field_text(&streamed, "decode"), "119 tok/s");

        assert_eq!(
            text(&request_line(
                &TERMINAL,
                &streamed,
                Columns::parse("time,decode").unwrap(),
                &ModelAliases::new()
            )),
            "23:41:02   119"
        );
        assert_eq!(
            text(&request_line(
                &TERMINAL,
                &streamed,
                Columns::parse("time,tokens").unwrap(),
                &ModelAliases::new()
            )),
            "23:41:02 18.2K→  891    99%"
        );

        // Without token progress the rate is estimated over the whole span
        // and marked approximate, with the span and chunk count in the popup.
        let mut estimated = streamed.clone();
        estimated.stream_timing = Some(StreamTiming {
            span: 1.5,
            max_gap: 0.6,
            chunks: 42,
            token_progress: None,
        });
        assert_eq!(
            rate_cell(&estimated),
            Some(("~594".to_string(), Some(WALNUT.dim)))
        );
        assert_eq!(
            field_text(&estimated, "decode"),
            "~594 tok/s (estimate; 1.50s, 42 chunks)"
        );
        estimated.stream_timing.as_mut().unwrap().chunks = 0;
        assert_eq!(
            field_text(&estimated, "decode"),
            "~594 tok/s (estimate; 1.50s)"
        );
        let timing = estimated.stream_timing.as_mut().unwrap();
        timing.span = 0.0001;
        timing.max_gap = timing.span;
        timing.chunks = 2;
        assert_eq!(
            field_text(&estimated, "decode"),
            "~8.9M tok/s (estimate; <1ms, 2 chunks)"
        );

        // A buffered generateContent response carries no stream timing and
        // therefore no rate.
        let mut buffered = streamed;
        buffered.stream_timing = None;
        buffered.path = "/v1internal:generateContent".into();
        assert_eq!(rate_cell(&buffered), None);
        assert_eq!(field_text(&buffered, "decode"), "not measured");
    }

    #[test]
    fn a_token_count_reads_whole_until_it_does_not_have_to() {
        assert_eq!(human_count(0), "0");
        assert_eq!(human_count(891), "891");
        assert_eq!(human_count(9_999), "9999");
        assert_eq!(human_count(10_000), "10.0K");
        assert_eq!(human_count(18_234), "18.2K");
        assert_eq!(human_count(182_000), "182K");
        assert_eq!(human_count(1_250_000), "1.2M");
    }

    fn populated() -> State {
        let mut state = State::new();
        state.viewport = 4;
        state.push(Event::Request(Arc::new(record("model-alpha", 200))));
        state.push(Event::Request(Arc::new(record("model-zeta", 500))));
        state.push(Event::Log {
            stamp: "23:41:03".to_string(),
            level: Level::Warning,
            message: "415 for zstd: resending identity".to_string(),
        });
        state
    }

    #[test]
    fn the_download_row_pairs_the_answer_with_what_the_agent_got() {
        let mut state = State::new();
        state.viewport = 4;
        // The tally only runs for the rows this state replays.
        state.recorded = true;
        // An encoded hop: a megabyte of answer left as a tenth of one. The
        // upstream hop is identity, so the agent leg is the pair the line shows.
        let mut paired = record("model-zeta", 200);
        paired.received = 1_000_000;
        paired.received_wire = 1_000_000;
        paired.upstream_encoding = "identity".to_string();
        paired.received_agent = 100_000;
        state.push(Event::Request(Arc::new(paired)));
        state.tick_recorded(&crate::watch::Window::default());
        let out = screen(140, 44, &state);
        assert!(out.contains("DOWNLOAD"), "{out}");
        assert!(out.contains("agent"), "the hop's own stat:\n{out}");
        assert!(out.contains("-90%"), "the hop's saving:\n{out}");
        // Both surfaces read like the upload side: one glued arrow, each size
        // in its own cell, and a saving that is a size rather than a repeated
        // pair.
        assert!(out.contains("17.44s  977KB→  98KB -90%"), "{out}");
        assert!(out.contains("agent 98KB (-90%)"), "{out}");

        // No agent figure — an identity hop, or a row from before the column —
        // keeps the single-size row every other test asserts.
        let plain = screen(140, 44, &populated());
        assert!(!plain.contains("agent"), "{plain}");
    }

    /// Behind a receiver the download is saved on the upstream hop, and an
    /// agent that asks for no coding (Codex) gets the answer as decoded. The
    /// line pairs the answer with what that hop carried, as the upload side
    /// does, and the upstream table counts what it kept off the wire.
    #[test]
    fn the_download_row_shows_what_the_upstream_hop_saved() {
        let mut state = State::new();
        state.viewport = 4;
        state.recorded = true;
        let mut hop = record("model-zeta", 200);
        hop.received = 1_000_000;
        hop.received_wire = 100_000;
        hop.upstream_encoding = "zstd".to_string();
        hop.received_agent = 0;
        state.push(Event::Request(Arc::new(hop.clone())));
        // Coded on both legs: the upstream hop is the pair, since that is
        // the one a receiver saves on.
        let mut both = hop;
        both.received_agent = 50_000;
        state.push(Event::Request(Arc::new(both)));
        state.tick_recorded(&crate::watch::Window::default());
        let out = screen(140, 44, &state);
        assert_eq!(out.matches("17.44s  977KB→  98KB -90%").count(), 2, "{out}");

        let mut view = StatsView {
            down_bytes: 1_000_000,
            down_wire_bytes: 100_000,
            ..StatsView::default()
        };
        assert_eq!(view.down_saved_bytes(), 900_000);
        view.down_wire_bytes = 1_100_000;
        assert_eq!(
            view.down_saved_bytes(),
            -100_000,
            "clamped where it is drawn"
        );
        state.models = vec![crate::tui::state::ModelRow {
            name: "codex".into(),
            view: StatsView {
                requests: 1,
                down_bytes: 1_000_000,
                down_wire_bytes: 100_000,
                ..StatsView::default()
            },
        }];
        let wide = screen(ROOMY_TABLE, 44, &state);
        let header = table_header(&wide);
        assert!(
            header.contains("down ") && header.contains("↓ saved"),
            "{wide}"
        );
        let row = wide
            .lines()
            .find(|line| line.starts_with("│ codex"))
            .expect("the codex row");
        assert!(row.contains("879KB"), "900,000 bytes saved:\n{wide}");
    }

    /// On the narrowest table that still has them, the sizes line up on the
    /// right under their headings, and the saved cell carries the ratio the
    /// HUD's upload row prints; a route that carried no body has none to give.
    #[test]
    fn the_sizes_line_up_on_the_right_and_the_saving_gives_its_ratio() {
        let mut state = State::new();
        state.models = vec![
            crate::tui::state::ModelRow {
                name: "codex".into(),
                view: StatsView {
                    requests: 1,
                    body_bytes: 1_000_000,
                    wire_bytes: 35_000,
                    ..StatsView::default()
                },
            },
            crate::tui::state::ModelRow {
                name: "catalog".into(),
                view: StatsView {
                    requests: 1,
                    ..StatsView::default()
                },
            },
        ];
        let out = screen(78, 44, &state);
        let cells = |name: &str| {
            out.lines()
                .find(|line| line.starts_with(&format!("│ {name} ")))
                .unwrap_or_else(|| panic!("the {name} row:\n{out}"))
                .trim_end_matches(['│', ' '])
                .to_string()
        };
        // 965,000 of 1,000,000 bytes: 96.5%, truncated.
        assert!(cells("codex").ends_with(" 942KB (-96%)"), "{out}");
        assert!(cells("catalog").ends_with(" 0B (-)"), "{out}");
        let header = table_header(&out);
        let end = |line: &str, text: &str| line.find(text).map(|at| at + text.len());
        assert_eq!(end(&cells("codex"), "977KB"), end(&header, "raw"), "{out}");
        assert_eq!(end(&cells("codex"), "34KB"), end(&header, "wire"), "{out}");
        assert_eq!(cells("codex").len(), header.len(), "{out}");
    }

    #[test]
    fn large_upstream_totals_keep_their_leading_digits_in_each_table_layout() {
        let mut state = State::new();
        let mib = 1024 * 1024;
        state.models.push(crate::tui::state::ModelRow {
            name: "codex".into(),
            view: StatsView {
                requests: 1,
                body_bytes: 152_706 * mib / 10,
                wire_bytes: 29_818 * mib / 10,
                ..StatsView::default()
            },
        });
        for width in [78, 103, 114, 146] {
            let out = screen(width, 44, &state);
            let row = out
                .lines()
                .find(|line| line.starts_with("│ codex"))
                .unwrap();
            let header = table_header(&out);
            assert_eq!(ends_at(row, "15270.6MB"), ends_at(&header, "raw"));
            assert_eq!(ends_at(row, "2981.8MB"), ends_at(&header, "wire"));
            assert_eq!(ends_at(row, "12288.8MB (-80%)"), ends_at(&header, "saved"));
        }
    }

    #[test]
    fn eleven_models_leave_room_for_events_and_rank_recent_activity() {
        let mut state = State::new();
        for n in 0..11 {
            state.models.push(crate::tui::state::ModelRow {
                name: format!("model-{n:02}"),
                view: StatsView::default(),
            });
        }
        assert!(state.recent_models().is_empty());
        assert!(!screen(100, 24, &state).contains("recent upstreams"));
        for n in [9, 2, 7, 4, 7] {
            state.push(Event::Request(Arc::new(record(
                &format!("model-{n:02}"),
                200,
            ))));
        }
        let names = |state: &State| {
            state
                .recent_models()
                .iter()
                .map(|row| row.name.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(names(&state), ["model-07", "model-04", "model-02"]);
        state.models[10].view.in_flight = 1;
        assert_eq!(names(&state), ["model-10", "model-07", "model-04"]);
        state.set_filter(crate::tui::state::Filter::Upstream("model-02".into()));
        assert_eq!(names(&state), ["model-10", "model-07", "model-04"]);
        for width in [78, 140] {
            let out = screen(width, 24, &state);
            assert!(out.contains("recent upstreams · 3/11"), "{out}");
            assert!(out.contains("socket bytes/s"), "{out}");
            let panes = panes(
                Rect::new(0, 0, width, 24),
                state.recent_models().len(),
                true,
            )
            .unwrap();
            assert_eq!(panes.models.unwrap().height, 6);
            assert!(panes.events.height >= 6);
            let table = out.lines().skip(5).take(6).collect::<Vec<_>>().join("\n");
            assert!(table.contains("model-10"), "{table}");
            assert!(!table.contains("model-02"), "{table}");
        }
        state.flights_available = false;
        assert_eq!(names(&state), ["model-07", "model-04", "model-02"]);
        assert_eq!(state.models.len(), 11);
    }

    #[test]
    fn compression_diagnostics_fit_without_hiding_the_coding() {
        let mut state = populated();
        state.models.push(crate::tui::state::ModelRow {
            name: "model-alpha".into(),
            view: StatsView::default(),
        });
        let view = &mut state.models[0].view;
        view.coding = Coding::Zstd;
        view.dict = false;
        view.dict_backoff_reason = Some(CompressionIssue::HashMismatch);
        view.dict_backoff_secs = 600;
        let wide = screen(STATUS_TABLE, 44, &state);
        assert!(wide.contains("compression status"), "{wide}");
        assert!(wide.contains("dcz hash mismatch; 600s"), "{wide}");
        assert!(wide.contains("zstd"), "{wide}");

        state.models[0].view.dict_backoff_secs = 0;
        let expired = screen(STATUS_TABLE, 44, &state);
        assert!(
            expired.contains("dcz hash mismatch; probe due"),
            "{expired}"
        );
        let narrow = screen(78, 44, &state);
        assert!(!narrow.contains("compression status"), "{narrow}");
        assert!(table_header(&narrow).ends_with("saved"), "{narrow}");

        state.models[0].view = StatsView::default();
        let historical = screen(STATUS_TABLE, 44, &state);
        assert!(!historical.contains("probe failed"), "{historical}");
        assert!(!historical.contains("backoff"), "{historical}");
        state.models[0].view.identity_reason = Some(CompressionIssue::EncodingRefused);
        state.models[0].view.identity_backoff_secs = 420;
        let identity = screen(STATUS_TABLE, 44, &state);
        assert!(identity.contains("identity"), "{identity}");
        assert!(identity.contains("415 backoff; 420s"), "{identity}");
    }

    #[test]
    fn a_roomy_terminal_shows_every_panel() {
        let out = screen(140, 44, &populated());
        assert!(out.contains("portway"), "{out}");
        assert!(out.contains("REQUESTS"), "{out}");
        assert!(out.contains("UPLOAD"), "{out}");
        assert!(out.contains("request body / turn"), "{out}");
        assert!(out.contains("socket bytes/s"), "{out}");
        assert!(out.contains("events"), "{out}");
        // Known routes read as `../<tail>` with the trunk elided; a pooled
        // connection is silent — only a fresh dial's line carries the mark.
        assert!(
            out.contains("model-alpha POST ../completions   688KB→ 206KB"),
            "{out}"
        );
        // One word over each field, where the lines used to repeat it.
        assert!(
            out.contains("│time     code model       route                upload"),
            "{out}"
        );
        assert!(!out.contains(" ttfb 17.44s"), "{out}");
        assert!(!out.contains("reused"), "{out}");
        assert!(out.contains("FOLLOW"), "{out}");
        assert!(out.contains("model-alpha"), "{out}");
        assert!(out.contains("415 for zstd"), "{out}");
        assert!(out.contains("quit"), "{out}");
    }

    #[test]
    fn a_short_terminal_drops_the_charts_then_the_table() {
        let mut state = populated();
        state.tick(
            &crate::router::Router::build(
                &crate::cli::Args::default().forwarder_config(),
                &[],
                &[(
                    "model-zeta".to_string(),
                    "https://example.invalid".to_string(),
                )],
                None,
            )
            .unwrap(),
        );

        let medium = screen(140, 14, &state);
        assert!(medium.contains("upstreams"), "{medium}");
        assert!(!medium.contains("socket bytes/s"), "{medium}");

        // Narrow: the tail columns go so the model names stay whole.
        let narrow = screen(78, 20, &state);
        assert!(table_header(&narrow).ends_with("saved"), "{narrow}");
        assert!(narrow.contains("model-zeta"), "{narrow}");
        assert!(table_header(&medium).contains("abort"), "{medium}");

        let short = screen(140, 11, &state);
        assert!(!short.contains("request body / turn"), "{short}");
        assert!(short.contains("events"), "{short}");
        assert!(short.contains("REQUESTS"), "{short}");
    }

    #[test]
    fn a_narrow_terminal_stacks_the_charts() {
        let out = screen(78, 40, &populated());
        assert!(out.contains("request body / turn"), "{out}");
        assert!(out.contains("socket bytes/s"), "{out}");
    }

    #[test]
    fn toggling_charts_gives_their_rows_to_events() {
        use crate::tui::{Action, Settings, key_press_action};
        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

        let key = KeyEvent::new(KeyCode::Char('v'), KeyModifiers::NONE);
        let settings = Settings::default();
        for (width, chart_rows) in [(140, CHART_HEIGHT), (78, 2 * CHART_HEIGHT)] {
            let mut state = populated();
            // Freeze the HUD's uptime for the frame comparison.
            state.coverage = Some(Duration::ZERO);
            let area = Rect::new(0, 0, width, 40);
            let models = state.recent_models().len();
            let original = screen(width, area.height, &state);
            assert!(original.contains("request body / turn"), "{original}");
            assert!(original.contains("socket bytes/s"), "{original}");
            let event_rows = events_height(area, models, state.show_charts);

            assert!(key_press_action(key, &mut state, &settings) == Action::LayoutChanged);
            let hidden = screen(width, area.height, &state);
            assert!(!hidden.contains("request body / turn"), "{hidden}");
            assert!(!hidden.contains("socket bytes/s"), "{hidden}");
            assert!(hidden.contains("events"), "{hidden}");
            assert_eq!(
                events_height(area, models, state.show_charts),
                event_rows + usize::from(chart_rows)
            );

            assert!(key_press_action(key, &mut state, &settings) == Action::LayoutChanged);
            assert_eq!(screen(width, area.height, &state), original);
        }
    }

    #[test]
    fn short_terminals_give_chart_space_to_events() {
        for width in [78, 140] {
            for height in [22, 23] {
                let out = screen(width, height, &populated());
                assert!(!out.contains("request body / turn"), "{out}");
                assert!(!out.contains("socket bytes/s"), "{out}");
                assert!(out.contains("events"), "{out}");
                for models in [0, 1, 3] {
                    let area = Rect::new(0, 0, width, height);
                    let layout = panes(area, models, true).unwrap();
                    assert!(layout.charts.is_none());
                    let table_height = layout.models.map_or(0, |table| table.height);
                    assert_eq!(layout.events.height, height - 6 - table_height);
                    assert_eq!(
                        events_height(area, models, true),
                        (height - 9 - table_height) as usize
                    );
                }
            }
        }
    }

    #[test]
    fn the_last_chart_standing_is_the_one_that_moves() {
        // Narrow enough to stack, with room for exactly one of the two.
        let mut state = populated();
        state.models.push(crate::tui::state::ModelRow {
            name: "model-alpha".into(),
            view: StatsView::default(),
        });
        let out = screen(78, 24, &state);
        assert!(out.contains("socket bytes/s"), "{out}");
        assert!(!out.contains("request body / turn"), "{out}");
    }

    #[test]
    fn an_unexpected_route_keeps_its_verb_and_path() {
        let mut state = populated();
        let mut probe = record("model-zeta", 200);
        probe.method = http::Method::GET;
        probe.path = "/metrics-tiny?model=model-zeta".to_string();
        probe.body_len = 0;
        state.push(Event::Request(Arc::new(probe)));
        let out = screen(140, 44, &state);
        assert!(out.contains("GET /metrics-tiny"), "{out}");
        // The query repeats the model span; that pair is for the popup.
        assert!(!out.contains("model=other_model"), "{out}");
    }

    #[test]
    fn a_fresh_dial_announces_itself_and_a_pooled_connection_stays_silent() {
        let mut state = populated();
        let mut fresh = record("model-zeta", 200);
        fresh.dns = Some(0.004);
        fresh.tcp = Some(0.028);
        fresh.tls = Some(0.061);
        state.push(Event::Request(Arc::new(fresh)));
        // One mark glued to the route, and no number beside it: the pooled
        // turns before it spell their route and say nothing else. No space in
        // the mark's own span — that would cost two columns, not one.
        let out = screen(140, 44, &state);
        let line = out
            .lines()
            .find(|line| line.contains("POST ../completions."))
            .expect("the fresh dial's line");
        assert!(
            line.contains("POST ../completions.  688KB→ 206KB"),
            "{line}"
        );
        // The mark has a cell of its own, so it moves nothing after it.
        let pooled = out
            .lines()
            .find(|line| line.contains("POST ../completions  "))
            .expect("a pooled turn's line");
        assert_eq!(line.find("688KB"), pooled.find("688KB"), "{out}");
        assert!(!line.contains(['●', '•']), "{line}");
        assert!(!line.contains("dial"), "{line}");

        // The cost itself is one keypress away, not gone.
        state.detail = true;
        let popup = screen(140, 44, &state);
        assert!(
            popup.contains("dialed in 93ms (dns 4ms, tcp 28ms, tls 61ms)"),
            "{popup}"
        );
    }

    #[test]
    fn a_tiny_terminal_says_so_instead_of_panicking() {
        // Too narrow, and too short even though it is wide.
        assert!(screen(10, 3, &populated()).contains("too small"));
        assert!(screen(200, 5, &State::new()).contains("too small"));
        // One cell: nothing to say, but it must still not panic.
        screen(1, 1, &State::new());
    }

    #[test]
    fn the_popups_render_over_the_dashboard() {
        let mut state = populated();
        state.help = true;
        let out = screen(140, 44, &state);
        assert!(out.contains("cycle the upstream filter"), "{out}");
        assert!(out.contains("requests in flight, live"), "{out}");
        assert!(out.contains("show or hide the charts"), "{out}");

        state.help = false;
        state.detail = true;
        state.scroll(-1);
        let out = screen(140, 44, &state);
        assert!(out.contains("upload acked in"), "{out}");
        assert!(
            out.contains("cut short") || out.contains("upstream body finished"),
            "{out}"
        );
    }

    /// A usage screen with a day in it: model-epsilon dominating through cache reads,
    /// and a model whose engine reports no cache detail at all. The numbers are
    /// the ones a real day produced.
    fn usage_state() -> State {
        let priced_model = spend::Row {
            model: "model-epsilon".to_string(),
            tier: None,
            requests: 869,
            prompt: 112_546_008,
            cached: 111_147_008,
            unreported: 0,
            completion: 478_284,
            reasoning: 211_829,
            long: 0,
            charge: Some(spend::Charge {
                input: 2.3783,
                cache_read: 18.8950,
                output: 4.0654,
                ..Default::default()
            }),
            ..Default::default()
        };
        let flash = spend::Row {
            model: "model-alpha".to_string(),
            tier: None,
            requests: 389,
            prompt: 42_881_773,
            cached: 0,
            unreported: 389,
            completion: 240_377,
            reasoning: 126_559,
            long: 0,
            charge: Some(spend::Charge {
                input: 3.8594,
                cache_read: 0.0,
                output: 0.0721,
                ..Default::default()
            }),
            ..Default::default()
        };
        let mut state = State::new();
        state.usage_open = true;
        state.usage = Some(spend::Table {
            since: 1_789_941_600.0,
            until: 1_790_008_865.0,
            first: None,
            total: spend::Row {
                model: "total".to_string(),
                tier: None,
                requests: 1_258,
                prompt: 155_427_781,
                cached: 111_147_008,
                unreported: 389,
                completion: 718_661,
                reasoning: 338_388,
                long: 0,
                charge: Some(spend::Charge {
                    input: 6.2377,
                    cache_read: 18.8950,
                    output: 4.1375,
                    ..Default::default()
                }),
                ..Default::default()
            },
            rows: vec![priced_model, flash],
            unpriced: 0,
            blind: 111,
            cut: 94,
        });
        state
    }

    #[test]
    fn long_usage_scrolls_through_models_total_and_notes_and_clamps_on_resize() {
        let mut state = usage_state();
        let table = state.usage.as_mut().unwrap();
        let model = table.rows[0].clone();
        table.rows = (0..40)
            .map(|i| {
                let mut row = model.clone();
                row.model = format!("scroll-model-{i:02}");
                row
            })
            .collect();

        let top = screen(120, 12, &state);
        assert!(top.contains("scroll-model-00"), "{top}");
        assert!(!top.contains("scroll-model-39"), "{top}");
        assert!(top.contains("PgUp/PgDn"), "{top}");
        assert!(state.usage_scroll_max.get() > 0);

        state.scroll_usage(isize::MAX);
        let bottom = screen(120, 12, &state);
        assert!(bottom.contains("scroll-model-39"), "{bottom}");
        assert!(bottom.contains("total"), "{bottom}");
        assert!(bottom.contains("back to the dashboard"), "{bottom}");
        assert!(bottom.contains("←→ window"), "{bottom}");
        assert!(!bottom.contains("scroll-model-00"), "{bottom}");

        state.page_usage(-1);
        let middle = screen(120, 12, &state);
        assert!(!middle.contains("back to the dashboard"), "{middle}");

        let expanded = screen(120, 60, &state);
        assert_eq!(state.usage_scroll.get(), 0);
        assert_eq!(state.usage_scroll_max.get(), 0);
        assert!(expanded.contains("scroll-model-00"), "{expanded}");
        assert!(expanded.contains("scroll-model-39"), "{expanded}");

        state.usage.as_mut().unwrap().rows.truncate(1);
        screen(120, 12, &state);
        assert_eq!(state.usage_scroll.get(), 0);
    }

    #[test]
    fn the_usage_screen_shows_the_day_by_model() {
        let state = usage_state();

        let out = screen(140, 20, &state);
        assert!(out.contains("usage — "), "{out}");
        assert!(out.contains("model-epsilon"), "{out}");
        // The window selector sits above the table, with the one in force
        // marked and the keys that move it named.
        assert!(out.contains("today"), "{out}");
        assert!(out.contains("yesterday"), "{out}");
        assert!(out.contains("7 days"), "{out}");
        assert!(out.contains("30 days"), "{out}");
        assert!(out.contains("←→ window"), "{out}");
        // 112,546,008 reads as `113M` at a glance: three digits already say
        // the scale.
        assert!(out.contains("113M"), "{out}");
        assert!(out.contains("98.8%"), "{out}");
        assert!(out.contains("478K"), "{out}");
        assert!(
            out.contains("$25.34"),
            "priced_model's share of the day:\n{out}"
        );
        assert!(out.contains("$29.27"), "the day's total:\n{out}");
        // The column that matters is present with the money split out beside
        // it, and the row that could not report a cache says so.
        assert!(out.contains("read$"), "{out}");
        assert!(out.contains("model-alpha"), "{out}");
        assert!(out.contains("n/a"), "an unknown rate is not 0.0%:\n{out}");

        assert!(out.contains("111 request(s)"), "{out}");
        assert!(
            out.contains("model-alpha: no cache read detail reported"),
            "{out}"
        );
        assert!(out.contains("they are not a bill"), "{out}");
        assert!(
            out.contains("338K of the 719K output tokens were thinking"),
            "the day's thinking share:\n{out}"
        );

        // A heading is drawn the way the cells under it are, so the column has one
        // right edge rather than two: the header's last cell ends where the
        // day's total does.
        let row = |needle: &str| {
            out.lines()
                .find(|line| line.contains(needle))
                .unwrap_or_else(|| panic!("no line with {needle:?} in:\n{out}"))
        };
        let header = row("reqs");
        for (heading, value) in [("total$", "$25.34"), ("cached", "111M")] {
            let head = header.find(heading).expect("heading") + heading.len();
            let cell = row("model-epsilon").find(value).expect("value") + value.len();
            assert_eq!(head, cell, "{heading} is not over its column:\n{out}");
        }

        // A narrower terminal keeps the counts and the total and drops the
        // breakdown; what is left still says what the day cost.
        let compact = screen(90, 20, &state);
        assert!(compact.contains("model-epsilon"), "{compact}");
        assert!(compact.contains("$25.34"), "{compact}");
        assert!(compact.contains("total$"), "{compact}");
        assert!(!compact.contains("read$"), "{compact}");

        // Below that there is no room for the columns, so it says so rather
        // than drawing half a table.
        assert!(screen(60, 20, &state).contains("too small"));
    }

    #[test]
    fn usage_matches_token_colors_to_charges_in_both_views() {
        let mut state = usage_state();
        state.usage_written = true;
        let table = state.usage.as_mut().unwrap();
        for row in [&mut table.rows[0], &mut table.total] {
            row.cache_write = 1234;
            row.charge.as_mut().unwrap().cache_write = 0.5;
        }
        for t in THEMES {
            state.theme = t;
            let mut terminal = Terminal::new(TestBackend::new(130, 20)).unwrap();
            terminal
                .draw(|frame| draw(frame, &state, &header()))
                .unwrap();
            let buffer = terminal.backend().buffer();
            let cell = |value: &str| {
                buffer
                    .content()
                    .chunks(130)
                    .find_map(|row| {
                        let text: String = row.iter().map(|cell| cell.symbol()).collect();
                        let start = text.find(value)?;
                        Some(&row[display_width(&text[..start])])
                    })
                    .unwrap_or_else(|| panic!("missing {value} in {}", t.id))
            };
            let costs = cost_lines(t, state.usage.as_ref().unwrap(), &state.aliases, 90);
            let priced = &costs[2];
            for (count, money, color) in [
                ("113M", "$2.38", t.usage.input),
                ("111M", "$18.89", t.usage.read),
                ("1234", "$0.500", t.usage.write),
                ("478K", "$4.07", t.usage.output),
            ] {
                assert_eq!(cell(count).fg, color);
                assert_eq!(cell(money).fg, color);
                let amount = priced
                    .spans
                    .iter()
                    .find(|s| s.content.trim() == money)
                    .unwrap();
                assert_eq!(amount.style.fg, Some(color));
            }
            assert_eq!(cell("model-epsilon").fg, t.events.model);
            assert!(cell("model-epsilon").modifier.contains(Modifier::BOLD));
            assert_eq!(cell("n/a").fg, t.dim);
            assert_eq!(cell("$25.84").fg, t.good);
            assert_eq!(cell("$29.77").bg, t.raised);
            assert!(cell("$29.77").modifier.contains(Modifier::BOLD));
        }
    }

    #[test]
    fn missing_prices_and_zero_charges_are_quiet_and_distinct() {
        let t = &WALNUT;
        let missing = charge_parts(t, None);
        let free = charge_parts(t, Some(spend::Charge::default()));
        for (unknown, zero) in missing.iter().zip(free) {
            assert_eq!(unknown, &Span::styled("-", t.dim));
            assert_eq!(zero, Span::styled("$0", t.dim));
        }
        assert_eq!(
            usage_total(t, None, "unpriced"),
            Span::styled("unpriced", t.dim)
        );
    }

    #[test]
    fn usage_toggles_written_tokens_without_changing_costs_or_column_alignment() {
        let mut state = usage_state();
        let table = state.usage.as_mut().unwrap();
        for row in [&mut table.rows[0], &mut table.total] {
            row.cache_write = 1234;
            row.charge.as_mut().unwrap().cache_write = 0.5;
        }
        for width in [USAGE_MIN_WIDTH, 85, USAGE_ROOMY] {
            let hidden = screen(width, 20, &state);
            assert!(hidden.contains("w writes"), "{hidden}");
            assert!(hidden.contains("98.8%"), "{hidden}");

            press(&mut state, KeyCode::Char('w'));
            let shown = screen(width, 20, &state);
            assert_eq!(shown.contains("98.8%"), width >= 85, "{shown}");
            for (out, written) in [(&hidden, false), (&shown, true)] {
                let header = out.lines().find(|line| line.contains("reqs")).unwrap();
                let model = out
                    .lines()
                    .find(|line| line.contains("model-epsilon"))
                    .unwrap();
                let total = out.lines().find(|line| line.contains("$29.77")).unwrap();
                assert_eq!(ends_at(header, "output"), ends_at(model, "478K"));
                assert_eq!(ends_at(header, "total$"), ends_at(total, "$29.77"));
                if width >= USAGE_ROOMY {
                    assert_eq!(ends_at(header, "write$"), ends_at(model, "$0.500"));
                }
                if written {
                    assert_eq!(ends_at(header, "written"), ends_at(model, "1234"));
                    assert_eq!(ends_at(header, "written"), ends_at(total, "1234"));
                } else {
                    assert!(!header.contains("written"), "{header}");
                    assert!(!model.contains("1234"), "{model}");
                    assert!(!total.contains("1234"), "{total}");
                }
            }
            press(&mut state, KeyCode::Char('w'));
            assert_eq!(screen(width, 20, &state), hidden);
        }
    }

    /// A model and its tier outgrow the 20 columns a label always had: the
    /// column widens to keep the whole name, in the table and in the costs
    /// popup, and the numbers stay in their columns beside it.
    #[test]
    fn a_tier_widens_the_label_column_rather_than_losing_its_name() {
        let mut state = usage_state();
        state.usage.as_mut().unwrap().rows[1].tier = Some("tier-ultrafast".into());
        let label = "model-alpha · tier-ultrafast";

        let out = screen(120, 20, &state);
        assert!(out.contains(label), "{out}");
        state.usage_rates = true;
        let out = screen(120, 20, &state);
        assert!(out.contains(label), "{out}");

        let lines: Vec<String> = cost_lines(
            &TERMINAL,
            state.usage.as_ref().unwrap(),
            &ModelAliases::new(),
            90,
        )
        .iter()
        .map(text)
        .collect();
        let column = |needle: &str| {
            let line = lines.iter().find(|line| line.contains(needle)).unwrap();
            line.chars().count()
        };
        assert_eq!(column(label), column("model-epsilon"), "{lines:#?}");
    }

    #[test]
    fn costs_scroll_to_lifetime_details_and_total() {
        let mut state = usage_state();
        let table = state.usage.as_mut().unwrap();
        let mut model = table.rows[0].clone();
        model.cache_write = 500;
        model.cache_write_5m = 500;
        table.rows = (0..40)
            .map(|i| {
                let mut row = model.clone();
                row.model = format!("cost-model-{i:02}");
                row
            })
            .collect();
        state.usage_rates = true;
        let top = screen(120, 12, &state);
        assert!(top.contains("cost-model-00"), "{top}");
        assert!(state.costs_scroll_max.get() > 0);
        state.scroll_costs(isize::MAX);
        let bottom = screen(120, 12, &state);
        assert!(bottom.contains("cost-model-39"), "{bottom}");
        assert!(bottom.contains("write 5m"), "{bottom}");
        assert!(bottom.contains("total"), "{bottom}");
        screen(120, 120, &state);
        assert_eq!(state.costs_scroll.get(), 0);
    }

    #[test]
    fn the_cost_total_counts_the_writes_its_money_covers() {
        let mut state = usage_state();
        let table = state.usage.as_mut().unwrap();
        let mut priced = table.rows[0].clone();
        priced.cache_write = 700;
        priced.cache_write_5m = 500;
        let charge = priced.charge.as_mut().unwrap();
        charge.cache_write = 0.003;
        charge.cache_write_5m = 0.002;
        let unpriced = spend::Row {
            model: "model-unpriced".to_string(),
            requests: 1,
            cache_write: 900,
            cache_write_5m: 900,
            charge: None,
            ..Default::default()
        };
        table.rows = vec![priced.clone(), unpriced.clone()];
        table.total = spend::Row {
            model: "total".to_string(),
            charge: priced.charge,
            cache_write: 1600,
            cache_write_5m: 1400,
            ..Default::default()
        };
        let lines: Vec<String> = cost_lines(&TERMINAL, table, &ModelAliases::new(), 90)
            .iter()
            .map(text)
            .collect();
        let total = lines
            .iter()
            .position(|line| line.contains("total "))
            .unwrap();
        let after: Vec<&str> = lines[total + 1..].iter().map(|line| line.trim()).collect();
        assert!(
            after.contains(&"write 5m: 500 tokens · $0.0020"),
            "{lines:#?}"
        );
        assert!(
            after.contains(&"write unknown TTL: 200 tokens · $0.0010"),
            "{lines:#?}"
        );
        // The unpriced row keeps its own tokens, unpriced.
        assert!(
            lines
                .iter()
                .any(|line| line.trim() == "write 5m: 900 tokens · unpriced"),
            "{lines:#?}"
        );
    }

    #[test]
    fn the_costs_popup_shows_the_breakdown_by_source() {
        let mut state = usage_state();
        // Closed, the cost breakdown is nowhere on the screen: it is a
        // question, not a column.
        let out = screen(120, 20, &state);
        assert!(!out.contains("cost by source"), "{out}");
        assert!(out.contains("p costs"), "the hint is always there:\n{out}");

        state.usage_rates = true;
        let out = screen(120, 20, &state);
        assert!(out.contains("cost by source"), "{out}");
        assert!(out.contains("model-epsilon"), "{out}");
        assert!(
            out.contains("total$"),
            "the window's money, per upstream:\n{out}"
        );
        // The three sources of a row that is in play, beside what that upstream
        // cost in this window.
        let lines: Vec<String> = cost_lines(
            &TERMINAL,
            state.usage.as_ref().unwrap(),
            &ModelAliases::new(),
            90,
        )
        .iter()
        .map(text)
        .collect();
        let priced_model = lines
            .iter()
            .find(|line| line.contains("model-epsilon"))
            .expect("priced_model has a cost row");
        for cell in ["$2.38", "$18.89", "$4.07", "$25.34"] {
            assert!(
                priced_model.contains(cell),
                "{cell} missing from {priced_model:?}"
            );
        }
        // A model with no cache detail still has its uncached prompt charged
        // at the input rate; its cache column is a real zero, not a dash.
        let flash = lines
            .iter()
            .find(|line| line.contains("model-alpha"))
            .expect("flash has a cost row");
        for cell in ["$3.86", "$0", "$0.072", "$3.93"] {
            assert!(flash.contains(cell), "{cell} missing from {flash:?}");
        }
        // The pooled total is the last row, bold and summed the same way.
        let total = lines
            .iter()
            .find(|line| line.starts_with(" total"))
            .expect("total row exists");
        for cell in ["$6.24", "$18.89", "$4.14", "$29.27"] {
            assert!(total.contains(cell), "{cell} missing from {total:?}");
        }
    }

    #[test]
    fn a_usage_screen_with_nothing_to_read_says_why() {
        let mut state = State::new();
        state.usage_open = true;
        state.usage_error =
            Some("no database at /tmp/x: nothing has been recorded yet".to_string());
        let out = screen(120, 20, &state);
        assert!(out.contains("nothing has been recorded yet"), "{out}");
    }

    #[test]
    fn ratios_survive_zero_traffic() {
        assert_eq!(ratio(0, 0), "-");
        assert_eq!(ratio(100, 0), "-");
        assert_eq!(upload_savings(100, 0, 0), "0B (-)");
        assert_eq!(ratio(1000, 250), "-75%");
        // Truncated, never rounded up to a -100% that claims nothing was sent.
        assert_eq!(ratio(547_000, 700), "-99%");
        // An incompressible body can come back bigger; the bar is clamped, so
        // the label must not claim a negative saving.
        assert_eq!(ratio(100, 200), "-0%");
    }

    #[test]
    fn a_failed_dial_keeps_its_raw_bytes_without_inflating_savings() {
        let mut state = State::new();
        state.recorded = true;
        for (status, wire_len) in [(502, 0), (200, 1_024)] {
            let mut request = record("mixed", status);
            request.body_len = 4_096;
            request.wire_len = wire_len;
            state.push(Event::Request(Arc::new(request)));
        }
        state.tick_recorded(&watch::Window::default());
        let out = screen(160, 44, &state);
        assert!(out.contains("raw 8KB"), "{out}");
        assert_eq!(out.matches("3KB (-75%)").count(), 2, "HUD and row:\n{out}");
        assert!(out.contains("2 turns · -75%"), "{out}");

        // Sending a fallback can cost more than the original body. The
        // chart, model and HUD should agree on the remaining savings.
        let mut retry = record("mixed", 200);
        retry.body_len = 4_096;
        retry.wire_len = 5_120;
        state.push(Event::Request(Arc::new(retry)));
        state.tick_recorded(&watch::Window::default());
        let out = screen(160, 44, &state);
        assert_eq!(out.matches("2KB (-25%)").count(), 2, "HUD and row:\n{out}");
        assert!(out.contains("3 turns · -25%"), "{out}");
    }

    /// The dashboard watching a forwarder it did not start: the model table is
    /// the tally of the rows that were replayed, the HUD says what window it is
    /// reading, and the counters a finished row cannot carry stay at zero.
    #[test]
    fn a_watched_forwarder_is_drawn_from_the_rows_it_recorded() {
        let mut state = State::new();
        state.recorded = true;
        state.push(Event::Request(Arc::new(record("model-zeta", 200))));

        let mut refused = record("model-zeta", 502);
        refused.coding = Coding::None;
        state.push(Event::Request(Arc::new(refused)));
        // The two counters the request path only wrote to the log.
        for (level, message) in [
            (Level::Warning, "415 for zstd: resending identity"),
            (
                Level::Info,
                "POST /v1/chat/completions -> agent left before the first byte",
            ),
        ] {
            state.push(Event::Log {
                stamp: "23:41:02".to_string(),
                level,
                message: message.to_string(),
            });
        }
        state.tick_recorded(&watch::Window {
            traffic: vec![(1024, 512); 3600],
            end: 3_600,
            coverage: Duration::from_secs(1_830),
        });

        assert_eq!(state.totals.requests, 2);
        assert_eq!(state.totals.encoded, 1);
        assert_eq!(state.totals.upstream_errors, 1);
        assert_eq!(state.totals.aborts, 1);
        assert_eq!(state.totals.retried_identity, 1);
        // No row can say either, so a window shows none of it.
        assert_eq!(state.totals.in_flight, 0);
        assert_eq!(state.totals.idle_conns, 0);

        let watching = Header {
            coding: String::new(),
            watching: Some(watch::WINDOW),
            ..header()
        };
        let out = screen_of(140, 44, &state, &watching);
        // The slot the compressor has in a live run, and how far back this one
        // reaches: an hour window, half an hour of rows to fill it.
        assert!(out.contains("watching 1h"), "{out}");
        assert!(out.contains("up 00:30:30"), "{out}");
        // The compressor slot is gone from the header line: nothing was
        // negotiated here, and no flag of this process is being honoured.
        let title = out.lines().next().unwrap();
        assert!(!title.contains("coding"), "{title}");
        assert!(out.contains("total 2"), "{out}");
        assert!(out.contains("encoded 1/2"), "{out}");
        assert!(out.contains("415-retry 1"), "{out}");
        assert!(out.contains("aborts 1"), "{out}");
        // The window is what the traffic chart draws: its peak is read off
        // the buckets the sample handed over, not off the events.
        let up = out
            .lines()
            .find(|line| line.contains("↑ up"))
            .expect("the up row");
        assert!(up.contains("1KB"), "{up}");
        let down = out
            .lines()
            .find(|line| line.contains("↓ down"))
            .expect("the down row");
        assert!(down.contains("0.5KB"), "{down}");
        // The model row adds up to the same totals.
        let row = out
            .lines()
            .find(|line| line.contains("model-zeta "))
            .expect("the model row");
        assert!(row.contains(" 2 "), "{row}");
    }

    /// Where a word ends on a line, in terminal columns.
    fn ends_at(line: &str, word: &str) -> usize {
        let at = line
            .find(word)
            .unwrap_or_else(|| panic!("no {word:?} in {line:?}"));
        display_width(&line[..at + word.len()])
    }

    fn assert_shade(line: &Line<'_>, value: &str, expected: Color) {
        let shade = line
            .spans
            .iter()
            .find(|span| span.content == value)
            .and_then(|span| span.style.fg);
        assert_eq!(shade, Some(expected), "{value:?} in {:?}", text(line));
    }

    #[test]
    fn event_colors_distinguish_transfers_times_and_nonzero_savings() {
        let t = &WALNUT;
        let aliases = ModelAliases::new();
        let mut req = record("astra", 200);
        let line = request_line(t, &req, Columns::ALL, &aliases);
        let colors = &t.events;
        for (value, shade) in [
            ("23:41:02", t.dim),
            ("200", t.dim),
            ("astra", colors.model),
            ("688KB", colors.raw),
            ("206KB", colors.wire),
            ("-70%", colors.saving),
            ("310ms", colors.duration),
            ("17.44s", colors.ttfb),
            ("0.5KB", colors.raw),
            ("0.1KB", colors.wire),
            ("-87%", colors.saving),
            ("18ms", colors.duration),
        ] {
            assert_shade(&line, value, shade);
        }

        req.wire_len = 0;
        req.received_wire = req.received + 1;
        let line = request_line(t, &req, Columns::ALL, &aliases);
        assert_shade(&line, "-", t.dim);
        assert_shade(&line, "-0%", t.dim);
    }

    #[test]
    fn only_named_models_are_bold_even_when_an_upstream_has_the_same_label() {
        let columns = Columns::parse("time,cut,model").unwrap();
        let aliases = ModelAliases::from([("model-a".into(), "chatgpt".into())]);
        let mut req = record("model-a", 200);
        req.upstream = "chatgpt".into();
        for t in THEMES.into_iter().chain([&TERMINAL]) {
            for (model, expected, bold) in [("model-a", t.events.model, true), ("", t.dim, false)] {
                req.model = model.into();
                let line = request_line(t, &req, columns, &aliases);
                assert_eq!(text(&line), "23:41:02 chatgpt");
                let name = line.spans.last().unwrap();
                assert_eq!(name.style.fg, Some(expected));
                assert_eq!(name.style.add_modifier.contains(Modifier::BOLD), bold);
            }
        }
    }

    #[test]
    fn hidden_status_prefers_the_time_or_route_and_never_highlights_an_upstream() {
        let t = &WALNUT;
        let aliases = ModelAliases::new();
        for (status, shade) in [(451, t.time), (502, t.bad)] {
            let mut req = record("astra", status);
            req.upstream = "chatgpt".into();
            for (name, normal) in [("astra", t.events.model), ("chatgpt", t.dim)] {
                let render =
                    |columns| request_line(t, &req, Columns::parse(columns).unwrap(), &aliases);
                let line = render("time,status,model");
                assert_shade(&line, &status.to_string(), shade);
                assert_shade(&line, "23:41:02", t.dim);
                assert_shade(&line, name, normal);
                let line = render("time,cut,model,route");
                assert_shade(&line, "23:41:02", shade);
                assert_shade(&line, name, normal);
                assert_shade(&line, "POST ../completions", t.dim);
                let line = render("model,route");
                assert_shade(&line, "POST ../completions", shade);
                assert_shade(&line, name, normal);
                assert_shade(
                    &render("model"),
                    name,
                    if req.model.is_empty() { t.dim } else { shade },
                );
                req.model.clear();
            }
        }
    }

    /// Every line puts a field in the same columns, under the header's word
    /// for it, whatever else the request has to show: a field it lacks leaves
    /// its cell blank instead of pulling the rest of the line left.
    #[test]
    fn request_lines_share_their_columns_under_one_header() {
        let aliases = ModelAliases::new();
        let mut full = record("model-with-a-longer-name", 200);
        full.usage = Some(Usage {
            prompt: 18_234,
            cached: Some(18_200),
            completion: 891,
            reasoning: None,
            cache_write: Some(12_000),
            cache_write_5m: None,
            cache_write_1h: None,
            cache_write_30m: None,
            cache_write_12h: None,
        });
        full.stream_timing = Some(StreamTiming {
            span: 7.5,
            max_gap: 0.1,
            chunks: 10,
            token_progress: Some(TokenProgress {
                start_at: 0.0,
                start_tokens: 0,
                end_at: 7.5,
                end_tokens: 891,
            }),
        });
        // Nothing uploaded, nothing counted, no rate, and a shorter name.
        let mut sparse = record("m", 200);
        sparse.body_len = 0;
        sparse.ttfb = 0.266;

        let widths = event_widths([&full, &sparse].into_iter(), &aliases);
        assert_eq!(widths.model, 24);
        let header = text(&events_header(&TERMINAL, Columns::ALL, widths, 0).line());
        let line = |record| {
            text(&super::request_line(
                &TERMINAL,
                record,
                Columns::ALL,
                widths,
                0,
                &aliases,
            ))
        };
        let (full, sparse) = (line(&full), line(&sparse));

        assert_eq!(
            full,
            "23:41:02  200 model-with-a-longer-name POST ../completions   \
             688KB→ 206KB -70% 310ms 17.44s  0.5KB→ 0.1KB -87%   18ms   119 \
             18.2K→  891    99%   12.0K"
        );
        assert_eq!(
            sparse,
            "23:41:02  200 m                        POST ../completions   \
             \x20                        266ms  0.5KB→ 0.1KB -87%   18ms"
        );
        assert_eq!(
            header,
            "time     code model                    route                \
             upload                     ttfb download                  tok/s \
             tokens      cached written"
        );
        // A right-aligned word ends where its numbers do, and the line that
        // has every field is exactly as wide as the header over it.
        assert_eq!(ends_at(&header, "ttfb"), ends_at(&full, "17.44s"));
        assert_eq!(ends_at(&header, "ttfb"), ends_at(&sparse, "266ms"));
        assert_eq!(ends_at(&header, "tok/s"), ends_at(&full, " 119"));
        assert_eq!(display_width(&header), display_width(&full));
        // A left-aligned one starts where its group does.
        assert_eq!(
            ends_at(&header, "download") - "download".len(),
            ends_at(&sparse, " 0.5KB") - " 0.5KB".len()
        );
    }

    #[test]
    fn event_gaps_expand_and_contract_without_moving_values_off_their_headers() {
        let mut state = State::new();
        state.columns = Columns::parse("sizes,ttfb,down,decode").unwrap();
        state.viewport = 2;
        let mut full = record("m", 200);
        full.usage = Some(Usage {
            completion: 891,
            ..Default::default()
        });
        full.stream_timing = Some(StreamTiming {
            span: 7.5,
            max_gap: 0.1,
            chunks: 10,
            token_progress: Some(TokenProgress {
                start_at: 0.0,
                start_tokens: 0,
                end_at: 7.5,
                end_tokens: 891,
            }),
        });
        let mut sparse = record("m", 200);
        sparse.body_len = 0;
        sparse.ttfb = 0.266;
        for request in [full, sparse] {
            state.push(Event::Request(Arc::new(request)));
        }

        // The four groups fill 63 cells before the two borders. Each
        // additional three cells buys one more space in all three gaps.
        for (width, extra) in [(65, 0), (68, 1), (71, 2), (100, 2), (67, 0)] {
            let out = screen(width, 24, &state);
            let (_, events) = out.split_once(" events ").unwrap();
            let row = |word| events.lines().find(|line| line.contains(word)).unwrap();
            let header = row("tok/s");
            let full = row("17.44s");
            let sparse = row("266ms");
            assert_eq!(ends_at(header, "ttfb"), 32 + extra);
            assert_eq!(ends_at(full, "17.44s"), ends_at(header, "ttfb"));
            assert_eq!(ends_at(sparse, "266ms"), ends_at(header, "ttfb"));
            assert_eq!(ends_at(full, "18ms"), ends_at(sparse, "18ms"));
            assert_eq!(ends_at(header, "tok/s"), 64 + 3 * extra);
            assert_eq!(ends_at(full, "119"), ends_at(header, "tok/s"));
        }
    }

    #[test]
    fn wide_upload_times_reclaim_event_spacing_before_clipping_the_download() {
        let mut state = State::new();
        state.columns = Columns::parse("sizes,ttfb,down").unwrap();
        state.viewport = 2;
        let mut slow = record("m", 200);
        slow.upload = Some(12.5);
        state.push(Event::Request(Arc::new(record("m", 200))));
        state.push(Event::Request(Arc::new(slow)));
        let out = screen(61, 24, &state);
        let (_, events) = out.split_once(" events ").unwrap();
        assert!(events.contains("12.50s 17.44s"), "{events}");
        assert!(events.contains("310ms 17.44s"), "{events}");
        assert_eq!(events.matches("18ms").count(), 2, "{events}");
    }

    #[test]
    fn event_gaps_reserve_the_full_last_group_and_require_two_groups() {
        let spacing = |columns, room| {
            let header = events_header(
                &WALNUT,
                Columns::parse(columns).unwrap(),
                EventWidths::default(),
                0,
            );
            event_spacing(&header, room)
        };
        let compact = DURATION_WIDTH + 1 + DOWN_GROUP;
        assert_eq!(spacing("ttfb,down", compact), 0);
        assert_eq!(spacing("ttfb,down", compact + 1), 1);
        assert_eq!(spacing("time,down", 100), 0);
        assert_eq!(spacing("time,model", 100), 0);
    }

    /// A name past its column's bound is clipped rather than widening every
    /// line, and a column never narrows while the filter stands.
    #[test]
    fn name_columns_are_bounded_and_only_grow() {
        let aliases = ModelAliases::new();
        let long = record("a-model-whose-name-runs-well-past-the-bound", 200);
        let widths = event_widths(std::iter::once(&long), &aliases);
        assert_eq!(widths.model, EVENT_MODEL.1);
        let line = text(&super::request_line(
            &TERMINAL,
            &long,
            Columns::parse("model,ttfb").unwrap(),
            widths,
            0,
            &aliases,
        ));
        assert_eq!(line, "a-model-whose-name-runs-wel… 17.44s");

        let mut state = State::new();
        state.viewport = 1;
        state.push(Event::Request(Arc::new(long)));
        screen(140, 44, &state);
        assert_eq!(state.event_widths.get().model, EVENT_MODEL.1);
        // The long name has scrolled out of the one-line pane.
        state.push(Event::Request(Arc::new(record("m", 200))));
        screen(140, 44, &state);
        assert_eq!(state.event_widths.get().model, EVENT_MODEL.1);
        state.set_filter(crate::tui::state::Filter::Trouble);
        assert_eq!(state.event_widths.get(), EventWidths::default());
    }

    /// A line carries the columns it was given and no others: turning one off
    /// closes its gap rather than leaving a hole, the cut mark takes the place
    /// of a separator instead of adding one, and the dial mark has a cell the
    /// route column keeps for it.
    #[test]
    fn a_request_line_carries_the_columns_it_was_given() {
        let mut record = record("model-zeta", 200);
        record.usage = Some(Usage {
            prompt: 18_234,
            cached: Some(18_200),
            completion: 891,
            reasoning: Some(742),
            cache_write: None,
            cache_write_5m: None,
            cache_write_1h: None,
            cache_write_30m: None,
            cache_write_12h: None,
        });
        assert_eq!(
            text(&request_line(
                &TERMINAL,
                &record,
                Columns::parse("time,tokens").unwrap(),
                &ModelAliases::new()
            )),
            "23:41:02 18.2K→  891    99%"
        );

        let narrowed = Columns::parse("status,cut,route").unwrap();
        assert_eq!(
            text(&request_line(
                &TERMINAL,
                &record,
                narrowed,
                &ModelAliases::new()
            )),
            " 200 POST ../completions"
        );
        record.complete = false;
        assert_eq!(
            text(&request_line(
                &TERMINAL,
                &record,
                narrowed,
                &ModelAliases::new()
            )),
            " 200✂POST ../completions",
            "the mark is one cell, so a cut line is no wider than a whole one"
        );

        // A fresh dial marks its route, glued, and moves nothing after it.
        let mut fresh = record;
        fresh.complete = true;
        fresh.dns = Some(0.004);
        fresh.tcp = Some(0.028);
        fresh.tls = Some(0.061);
        assert_eq!(
            text(&request_line(
                &TERMINAL,
                &fresh,
                narrowed,
                &ModelAliases::new()
            )),
            " 200 POST ../completions."
        );

        // Everything off is a request too, and an empty line answers it.
        assert_eq!(
            text(&request_line(
                &TERMINAL,
                &fresh,
                Columns::parse("").unwrap(),
                &ModelAliases::new()
            )),
            ""
        );
    }
    /// The web console ports these formatters to JavaScript; one fixture,
    /// asserted on both sides, keeps the two printing the same text.
    #[test]
    fn the_web_formatters_share_this_fixture() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/webui/test/fixtures/format.json"
        );
        let fixture: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let cases = |name: &str| fixture[name].as_array().unwrap().clone();
        let text = |case: &serde_json::Value| case[1].as_str().unwrap().to_string();
        for case in cases("human") {
            assert_eq!(logfmt::human(case[0].as_u64().unwrap()), text(&case));
        }
        for case in cases("human_time") {
            assert_eq!(logfmt::human_time(case[0].as_f64().unwrap()), text(&case));
        }
        for case in cases("human_count") {
            assert_eq!(logfmt::human_count(case[0].as_u64().unwrap()), text(&case));
        }
        for case in cases("human_tok_rate") {
            assert_eq!(
                logfmt::human_tok_rate(case[0].as_f64().unwrap()),
                text(&case)
            );
        }
        for case in cases("span") {
            let seconds = Duration::from_secs(case[0].as_u64().unwrap());
            assert_eq!(logfmt::span(seconds), text(&case));
        }
        for case in cases("uptime") {
            assert_eq!(uptime(case[0].as_u64().unwrap()), text(&case));
        }
        for case in cases("ratio") {
            let pair = (case[0][0].as_u64().unwrap(), case[0][1].as_u64().unwrap());
            assert_eq!(ratio(pair.0, pair.1), text(&case));
        }
        for case in cases("dollars") {
            assert_eq!(dollars(case[0].as_f64().unwrap()), text(&case));
        }
        for case in cases("share") {
            let pair = (case[0][0].as_u64().unwrap(), case[0][1].as_u64().unwrap());
            assert_eq!(share(pair.0, pair.1).as_deref(), case[1].as_str());
        }
        for case in cases("label") {
            let (model, tier) = (case[0][0].as_str().unwrap(), case[0][1].as_str());
            assert_eq!(spend::label(model, tier), text(&case));
        }
    }

    /// One of each screen the dashboard draws, with something on every part
    /// of it: the panes with a highlighted line, then each popup and dialog.
    fn scenes() -> Vec<(&'static str, State)> {
        let dashboard = || {
            let mut state = populated();
            state.models = vec![crate::tui::state::ModelRow {
                name: "codex".into(),
                view: StatsView {
                    requests: 2,
                    in_flight: 1,
                    body_bytes: 1_000_000,
                    wire_bytes: 35_000,
                    down_bytes: 1_000_000,
                    down_wire_bytes: 100_000,
                    upstream_errors: 1,
                    ..StatsView::default()
                },
            }];
            state.scroll(-1);
            state
        };
        let registry = crate::flights::Flights::default();
        let flight = registry.begin("alpha", "", &http::Method::POST, "/v1/messages", 100);
        let mut scenes = vec![("dashboard", dashboard())];
        type Open = fn(&mut State);
        let opened: [(&str, Open); 6] = [
            ("help", |state| state.help = true),
            ("columns", |state| state.picker = true),
            ("themes", |state| state.themes = true),
            ("detail", |state| state.detail = true),
            ("flights", |state| state.flights_open = true),
            ("flights-empty", |state| {
                state.flights.clear();
                state.flights_open = true;
            }),
        ];
        for (name, open) in opened {
            let mut state = dashboard();
            state.flights = vec![flight.view()];
            open(&mut state);
            scenes.push((name, state));
        }
        scenes.push(("usage", usage_state()));
        let mut costs = usage_state();
        costs.usage_rates = true;
        scenes.push(("costs", costs));
        scenes
    }

    /// The name takes the cursor's background, the sample keeps its own.
    #[test]
    fn the_theme_picker_names_every_theme_and_marks_the_cursor() {
        let mut state = populated();
        state.theme = &crate::tui::theme::CATPPUCCIN_LATTE;
        state.themes = true;
        state.themes_at = THEMES.iter().position(|&t| t == state.theme).unwrap();
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal
            .draw(|frame| draw(frame, &state, &header()))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let rows: Vec<String> = buffer
            .content()
            .chunks(100)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect())
            .collect();
        for theme in THEMES {
            assert!(
                rows.iter().any(|row| row.contains(theme.name)),
                "{}",
                theme.name
            );
        }
        assert!(rows.iter().any(|row| row.contains("↵ keep")), "{rows:#?}");
        let at = rows
            .iter()
            .position(|row| row.contains("> Catppuccin Latte"))
            .unwrap();
        let column = rows[at].find("Catppuccin Latte").unwrap();
        let cell = &buffer.content()[at * 100 + rows[at][..column].chars().count()];
        assert_eq!(Some(cell.bg), state.theme.select_raised);
        for theme in theme::available() {
            let at = rows
                .iter()
                .position(|row| row.contains(theme.name))
                .unwrap();
            if theme.surface == Color::Reset {
                assert!(rows[at].contains("Use terminal colors"));
                continue;
            }
            let column = rows[at].find("-99%").unwrap();
            let cell = &buffer.content()[at * 100 + rows[at][..column].chars().count()];
            assert_eq!((cell.fg, cell.bg), (theme.events.saving, theme.surface));
        }
        state.themes_at = THEMES.len() - 1;
        state.theme = THEMES[state.themes_at];
        let short = screen(44, 10, &state);
        assert!(
            short.contains(&format!("> {}", state.theme.name)) && short.contains("↵ keep"),
            "{short}"
        );
    }

    /// A catalog fetch counts, but a successful one is not a line: the event
    /// list is the agent's turns. One that failed is trouble, and shows.
    #[test]
    fn a_catalog_fetch_is_counted_but_not_listed() {
        let mut state = State::new();
        state.viewport = 4;
        let mut fetch = record("", 200);
        fetch.upstream = "codex".to_string();
        fetch.method = http::Method::GET;
        fetch.path = "/codex/models".to_string();
        fetch.body_len = 0;
        fetch.wire_len = 0;
        state.push(Event::Request(Arc::new(fetch.clone())));
        state.push(Event::Request(Arc::new(record("model-alpha", 200))));
        assert_eq!(state.len(), 1);
        let out = screen(140, 30, &state);
        assert!(!out.contains("/models"), "{out}");
        assert!(out.contains("model-alpha"), "{out}");

        // A redirect is not the catalog either, and stays like a failure.
        fetch.status = 302;
        state.push(Event::Request(Arc::new(fetch.clone())));
        assert_eq!(state.len(), 2);
        fetch.status = 503;
        state.push(Event::Request(Arc::new(fetch)));
        assert_eq!(state.len(), 3);
        assert!(screen(140, 30, &state).contains("GET /codex/models"));
    }

    #[test]
    fn background_requests_and_disconnect_logs_hide_by_default_and_reveal_with_toggle() {
        use crate::tui::state::Filter;
        use http::Method;

        let mut state = State::new();
        state.viewport = 20;
        let request = |upstream: &str, method, path: &str| RequestRecord {
            upstream: upstream.into(),
            method,
            path: path.into(),
            ..record("", 200)
        };
        let quiet = [
            ("google", Method::POST, "/v1internal:loadCodeAssist"),
            ("google", Method::POST, "/v1internal:fetchUserInfo"),
            ("google", Method::POST, "/v1internal:fetchAdminControls"),
            (
                "google",
                Method::POST,
                "/google/v1internal:retrieveUserQuotaSummary",
            ),
            (
                "google",
                Method::POST,
                "/v1internal:fetchAvailableModels?alt=json",
            ),
            ("google", Method::POST, "/v1internal:listExperiments"),
            ("google", Method::POST, "/v1internal:writeTrajectoryAcls"),
            (
                "google",
                Method::GET,
                "/google/v1internal/cascadeNuxes?alt=json",
            ),
            (
                "chatgpt",
                Method::POST,
                "/backend-api/codex/analytics-events/events",
            ),
            ("chatgpt", Method::GET, "/backend-api/wham/usage"),
            ("chatgpt", Method::GET, "/backend-api/ps/plugins/installed"),
        ];
        for (upstream, method, path) in quiet {
            state.push(Event::Request(Arc::new(request(upstream, method, path))));
        }
        state.push(Event::Log {
            stamp: "23:41:03".into(),
            level: Level::Info,
            message: "GET /backend-api/ps/plugins/tooling-state/turtle -> upstream=chatgpt reason=client_disconnect phase=response_headers elapsed=0.128s | agent left before the first byte".into(),
        });
        assert_eq!(state.seen, 11);
        assert!(state.is_empty());
        state.set_filter(Filter::Upstream("chatgpt".into()));
        assert!(state.is_empty());

        // Toggling background events on reveals them under the current filter
        // and annotates the event header with +bg.
        state.toggle_background();
        assert_eq!(state.len(), 3);
        let out = screen(140, 30, &state);
        assert!(out.contains("filter chatgpt +bg"), "{out}");
        assert!(out.contains("chatgpt"), "{out}");
        state.set_filter(Filter::All);
        assert_eq!(state.len(), 12);
        let all_out = screen(140, 30, &state);
        assert!(all_out.contains("filter all +bg"), "{all_out}");
        assert!(all_out.contains("tooling-state/turtle"), "{all_out}");
        state.toggle_background();
        assert!(state.is_empty());

        let check = request("google", Method::POST, "/v1internal:loadCodeAssist");
        for (status, complete) in [(302, true), (403, true), (451, true), (200, false)] {
            let mut problem = check.clone();
            problem.status = status;
            problem.complete = complete;
            state.push(Event::Request(Arc::new(problem)));
        }
        for visible in [
            request(
                "google",
                Method::POST,
                "/v1internal:streamGenerateContent?alt=sse",
            ),
            request("anthropic", Method::POST, "/v1/messages"),
            RequestRecord {
                model: "model-a".into(),
                ..check.clone()
            },
            RequestRecord {
                usage: Some(Usage::default()),
                ..check
            },
        ] {
            state.push(Event::Request(Arc::new(visible)));
        }
        // Turn client_disconnect logs stay visible by default.
        state.push(Event::Log {
            stamp: "23:41:04".into(),
            level: Level::Info,
            message: "POST /responses -> 200 | upstream=codex reason=client_disconnect phase=response_body elapsed=5.000s".into(),
        });
        assert_eq!(state.len(), 9);
        state.set_filter(Filter::Trouble);
        assert_eq!(state.len(), 3);
    }

    #[test]
    fn model_less_request_line_falls_back_to_dim_upstream_while_detail_keeps_dash() {
        let mut req = record("", 200);
        req.upstream = "chatgpt".into();
        req.method = http::Method::POST;
        req.path = "/backend-api/ps/mcp".into();
        let line = request_line(
            &TERMINAL,
            &req,
            Columns::parse("model").unwrap(),
            &ModelAliases::default(),
        );
        assert_eq!(text(&line), "chatgpt");
        assert_eq!(line.spans[0].style.fg, Some(TERMINAL.dim));

        let mut bare = req.clone();
        bare.upstream.clear();
        let bare_line = request_line(
            &TERMINAL,
            &bare,
            Columns::parse("model").unwrap(),
            &ModelAliases::default(),
        );
        assert_eq!(text(&bare_line), "-");
        assert_eq!(bare_line.spans[0].style.fg, Some(TERMINAL.dim));

        let details = detail_lines(&TERMINAL, &req, &ModelAliases::default())
            .iter()
            .map(text)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(details.contains("upstream        chatgpt"), "{details}");
        assert!(details.contains("model           -"), "{details}");
    }

    /// A theme that paints its own ground paints all of it. A cell left at
    /// `Reset` is the terminal's own color showing through: a dark hole in a
    /// light theme, with whatever text it holds drawn for the other one.
    #[test]
    fn a_painted_theme_leaves_no_cell_to_the_terminal() {
        for theme in THEMES {
            for (name, mut state) in scenes() {
                state.theme = theme;
                for (width, height) in [(150, 44), (80, 24), (40, 8)] {
                    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                    terminal
                        .draw(|frame| draw(frame, &state, &header()))
                        .unwrap();
                    let buffer = terminal.backend().buffer();
                    for (at, cell) in buffer.content().iter().enumerate() {
                        assert!(
                            cell.fg != Color::Reset && cell.bg != Color::Reset,
                            "{} {name} at {width}x{height}: ({}, {}) is {cell:?}",
                            theme.id,
                            at % width as usize,
                            at / width as usize,
                        );
                    }
                }
            }
        }
    }
    #[test]
    fn aliases_render_existing_events_without_changing_identity() {
        let id = "vendor/a-long-model-name";
        let mut state = State::new();
        state.viewport = 10;
        state.push(Event::Request(Arc::new(record(id, 200))));
        state.push(Event::Request(Arc::new(record(
            "vendor/another-model",
            200,
        ))));
        assert!(screen(200, 30, &state).contains(id));
        state.aliases = Arc::new(ModelAliases::from([
            (id.into(), "friendly".into()),
            ("vendor/another-model".into(), "friendly".into()),
            ("all".into(), "not-the-filter".into()),
        ]));
        let shown = screen(200, 30, &state);
        assert!(shown.contains("friendly"));
        assert!(shown.contains("filter all"));
        assert!(!shown.contains("not-the-filter"));
        assert!(!shown.contains(id));
        assert_eq!(state.len(), 2);
        state.set_filter(crate::tui::state::Filter::Upstream(id.into()));
        assert_eq!(
            state.len(),
            1,
            "shared labels must not merge filter identities"
        );
        let raw = record(id, 200);
        let details = detail_lines(&TERMINAL, &raw, &state.aliases)
            .iter()
            .map(text)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(details.contains("friendly") && details.contains(id));
        assert_eq!(raw.model, id);
        state.aliases = Arc::new(ModelAliases::new());
        assert!(screen(200, 30, &state).contains(id));
    }
    #[test]
    fn usage_aliases_preserve_tiers_totals_and_costs() {
        let mut state = usage_state();
        let table = state.usage.as_ref().unwrap();
        let id = table.rows[0].model.clone();
        let cost = table.cost();
        state.aliases = Arc::new(ModelAliases::from([(id.clone(), "friendly-usage".into())]));
        let rendered = screen(160, 50, &state);
        assert!(rendered.contains("friendly-usage"), "{rendered}");
        state.usage_rates = true;
        assert!(screen(160, 50, &state).contains("friendly-usage"));
        assert_eq!(state.usage.as_ref().unwrap().cost(), cost);
        assert_eq!(state.usage.as_ref().unwrap().rows[0].model, id);
    }

    #[test]
    fn clipped_respects_wide_unicode_zero_width_and_sparkline_shows_newest_bucket() {
        assert_eq!(clipped("abcdef", 0), "");
        assert_eq!(clipped("abcdef", 1), "…");
        assert_eq!(clipped("한글모델", 5), "한글…");
        assert!(display_width(&clipped("한글모델", 5)) <= 5);
        assert_eq!(dollars(f64::NAN), "-");
        assert_eq!(dollars(-1.25), "-$1.25");

        // A single spike in the newest bucket must actually be visible on the
        // sparkline, not clipped off the right edge by an off-by-2 width bug.
        let mut state = State::new();
        state.recorded = true;
        let mut traffic = vec![(0u64, 0u64); 120];
        *traffic.last_mut().unwrap() = (8_192, 0);
        state.tick_recorded(&crate::watch::Window {
            traffic,
            end: 120,
            coverage: Duration::from_secs(120),
        });
        let out = screen(120, 30, &state);
        let up_line = out.lines().find(|line| line.contains("↑ up")).unwrap();
        assert!(up_line.contains("8KB"), "{up_line}");
        assert!(
            up_line.chars().any(|c| ('▁'..='█').contains(&c)),
            "newest bucket must draw a sparkline bar:\n{out}"
        );
    }
}
