// SPDX-License-Identifier: MIT OR Apache-2.0
//! Keys and the mouse. A click on a hint is replayed as the key it names,
//! so both take one path.

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEventKind};

use ztop_core::collector::Collector;

use crate::draw::header::header_height;
use crate::draw::status_parts;
use crate::draw::table::{Columns, procs_io_visible, split_table_area, table_scroll};
use crate::run::run_plan;
use crate::ui::{DetailKind, MenuKind, Screen, SetupPane, SortKey, Ui};

/// Drive the state with one pressed key; true when the key quits. An
/// action on a process is carried out by `collector`, which reaches the
/// machine the samples come from.
///
/// Both the keyboard and the mouse feed this: a click on a function-bar
/// hint is replayed as the key press its label names, so the two paths
/// stay one code path.
pub(crate) fn handle_key_with(ui: &mut Ui, collector: &mut dyn Collector, key: KeyEvent) -> bool {
    match key.code {
        // Ctrl-C always quits, even while typing a filter.
        KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => return true,
        // Ctrl-L forces a full repaint, top-style. It works everywhere,
        // including while a prompt or menu is open.
        KeyCode::Char('l') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            ui.redraw_requested = true;
        }
        // F1 opens the help overlay from anywhere, prompts included.
        KeyCode::F(1) => ui.help = !ui.help,
        // While the help overlay is open every other key just closes it;
        // nothing underneath (setup, menu, filter) reacts to it.
        _ if ui.help => ui.help = false,
        // While the setup screen (F2) is open the keys drive
        // it: Esc/F2 close it (saving), j/k move, Space or
        // Enter toggle the selected option; everything else
        // — including the table keys — does nothing.
        KeyCode::Esc if ui.screen == Screen::Setup => {
            // In an editor pane Esc returns to the main pane; from the
            // main pane it saves and closes.
            if ui.setup_pane == SetupPane::Main {
                ui.finish_setup(ui.config.save());
            } else {
                ui.setup_pane = SetupPane::Main;
                ui.setup_select = 0;
            }
        }
        KeyCode::F(2) if ui.screen == Screen::Setup => {
            ui.finish_setup(ui.config.save());
        }
        KeyCode::Char('j') | KeyCode::Down if ui.screen == Screen::Setup => {
            ui.setup_next();
        }
        KeyCode::Char('k') | KeyCode::Up if ui.screen == Screen::Setup => {
            ui.setup_prev();
        }
        KeyCode::Enter | KeyCode::Char(' ') if ui.screen == Screen::Setup => {
            ui.setup_toggle();
        }
        KeyCode::Char(',') if ui.screen == Screen::Setup => ui.setup_move(-1),
        KeyCode::Char('.') if ui.screen == Screen::Setup => ui.setup_move(1),
        _ if ui.screen == Screen::Setup => {}
        KeyCode::Tab => ui.cycle_sort(),
        // While the filter prompt is open the keys edit it:
        // Esc closes, Backspace erases, everything printable
        // types — including `q` and `i`.
        KeyCode::Esc if ui.filter.is_some() => ui.close_filter(),
        KeyCode::Backspace if ui.filter.is_some() => ui.filter_pop(),
        KeyCode::Char(c) if ui.filter.is_some() => ui.filter_push(c),
        // While the search prompt is open the keys edit it:
        // F3 repeats the search, Esc/Enter close, Backspace
        // erases, everything printable types.
        KeyCode::Esc if ui.search.is_some() => ui.close_search(),
        KeyCode::Backspace if ui.search.is_some() => ui.search_pop(),
        KeyCode::F(3) if ui.search.is_some() => ui.search_next(),
        KeyCode::Enter if ui.search.is_some() => ui.close_search(),
        KeyCode::Char(c) if ui.search.is_some() => ui.search_push(c),
        // While the signal menu is open the keys drive it:
        // Esc closes, j/k move, Enter sends to the targets.
        KeyCode::Esc if ui.menu.is_some() => ui.close_menu(),
        KeyCode::Char('j') | KeyCode::Down if ui.menu.is_some() => ui.menu_next(),
        KeyCode::Char('k') | KeyCode::Up if ui.menu.is_some() => ui.menu_prev(),
        KeyCode::Enter if ui.menu.is_some() => {
            if let Some(plan) = ui.confirm_menu() {
                run_plan(ui, collector, &plan);
            }
        }
        _ if ui.menu.is_some() => {}
        // While a trace overlay is open the keys scroll it: Esc or q
        // closes (which also stops the tracer), j/k move, everything
        // else does nothing.
        KeyCode::Esc | KeyCode::Char('q') if ui.trace.is_some() => ui.close_trace(),
        KeyCode::Char('j') | KeyCode::Down if ui.trace.is_some() => ui.trace_scroll(false),
        KeyCode::Char('k') | KeyCode::Up if ui.trace.is_some() => ui.trace_scroll(true),
        _ if ui.trace.is_some() => {}
        // While a detail overlay is open the keys scroll it: Esc or q
        // closes, j/k move, everything else does nothing.
        KeyCode::Esc | KeyCode::Char('q') if ui.detail.is_some() => ui.close_detail(),
        KeyCode::Char('j') | KeyCode::Down if ui.detail.is_some() => ui.detail_scroll(true),
        KeyCode::Char('k') | KeyCode::Up if ui.detail.is_some() => ui.detail_scroll(false),
        _ if ui.detail.is_some() => {}
        KeyCode::Char('q') | KeyCode::Esc => return true,
        // `a` flips between the process table and the Apple
        // Silicon screen; on the silicon screen the table
        // keys have no meaning, so they do nothing.
        // `a`, `d`, `n` and `t` each address one extra screen; a second
        // press returns to the process table.
        KeyCode::Char('a') => ui.goto_screen(Screen::AppleSilicon),
        KeyCode::Char('d') => ui.goto_screen(Screen::Disk),
        KeyCode::Char('n') => ui.goto_screen(Screen::Network),
        KeyCode::Char('o') => ui.goto_screen(Screen::Io),
        KeyCode::Char('t') => ui.goto_screen(Screen::Thermal),
        KeyCode::Char('g') => ui.goto_screen(Screen::Gpus),
        // `e` and `l` read the first tagged row (else the cursor's) live
        // from the OS: the environment, the open files.
        KeyCode::Char('e') => ui.open_detail(DetailKind::Environment),
        KeyCode::Char('l') => ui.open_detail(DetailKind::OpenFiles),
        KeyCode::Char('s') => ui.open_trace(),
        // `Z` pauses sampling: the picture freezes but the keys keep
        // working; a second press resumes. Global, like the screens.
        KeyCode::Char('Z') => ui.paused = !ui.paused,
        // `H` cycles thread visibility, htop's H and K on one key: from
        // the default (kernel threads shown, userland threads hidden)
        // through showing the userland threads too, to hiding the
        // kernel threads as well, and back. `K` stays with the signal
        // menu here (decision 0027).
        KeyCode::Char('H') => ui.cycle_threads(),
        // `p` toggles the program path in the name column; ztop shows
        // the path whenever the OS reports one, so this turns it off.
        KeyCode::Char('p') => ui.show_path = !ui.show_path,
        // F2 opens the setup screen from any sample screen.
        KeyCode::F(2) if ui.screen != Screen::Setup => ui.open_setup(),
        // On the extra screens the table keys have no meaning, so they
        // do nothing.
        _ if ui.screen != Screen::ProcessTable => {}
        KeyCode::Char('i') => ui.toggle_direction(),
        // htop's M/P/T sort shortcuts; uppercase like `K` (decision 0012),
        // since lowercase `t` opens the thermal screen.
        KeyCode::Char('M') => ui.sort_by(SortKey::Mem),
        KeyCode::Char('P') => ui.sort_by(SortKey::Cpu),
        KeyCode::Char('T') => ui.sort_by(SortKey::TotalTime),
        KeyCode::F(3) => ui.toggle_search(),
        KeyCode::F(4) => ui.toggle_filter(),
        KeyCode::Char('u') => ui.cycle_user_filter(),
        KeyCode::Char(' ') => ui.toggle_tag(),
        KeyCode::Char('c') => ui.tag_children(),
        KeyCode::Char('U') => ui.untag_all(),
        KeyCode::F(9) | KeyCode::Char('K') => ui.open_menu(),
        KeyCode::Char('I') => ui.open_picker(MenuKind::IoPriority),
        KeyCode::Char('A') => ui.open_picker(MenuKind::Affinity),
        KeyCode::F(7) => {
            if let Some(plan) = ui.renice_plan(-1) {
                run_plan(ui, collector, &plan);
            }
        }
        KeyCode::F(8) => {
            if let Some(plan) = ui.renice_plan(1) {
                run_plan(ui, collector, &plan);
            }
        }
        KeyCode::Char('f') | KeyCode::Char('F') => ui.toggle_follow(),
        KeyCode::F(5) => ui.toggle_tree(),
        KeyCode::Enter => ui.toggle_collapse(),
        KeyCode::Char('j') | KeyCode::Down => ui.select_next(),
        KeyCode::Char('k') | KeyCode::Up => ui.select_prev(),
        _ => {}
    }
    false
}

/// The screen a click on the tab strip's row lands on: the label under
/// the column, or `None` between labels. Mirrors `tab_bar`'s widths.
fn tab_at(ui: &Ui, column: u16) -> Option<Screen> {
    const TABS: [(Screen, &str); 7] = [
        (Screen::ProcessTable, "main"),
        (Screen::AppleSilicon, "silicon"),
        (Screen::Gpus, "gpus"),
        (Screen::Disk, "disks"),
        (Screen::Network, "net"),
        (Screen::Io, "io"),
        (Screen::Thermal, "temps"),
    ];
    let mut offset = 0u16;
    for (screen, label) in TABS {
        let width = label.chars().count() as u16;
        if column < offset + width {
            return Some(screen);
        }
        if ui.screen == screen {
            offset += width + 1; // "] " after the active label
        } else {
            offset += width + 2; // two spaces after an inactive label
        }
    }
    None
}

/// The key a click on the status line replays: the label the click lands
/// on names its key ("tab: sort"), while state text (filter, search,
/// tags, notices) replays nothing. The labels here and the hints in
/// `status_parts` must stay in step.
fn status_hint_at(ui: &Ui, column: u16) -> Option<KeyEvent> {
    let line = status_parts(ui).join(" · ");
    let len = line.chars().count() as u16;
    let column = column.min(len);
    let mut offset = 0;
    for item in line.split(" · ") {
        let width = item.chars().count() as u16;
        if column < offset + width {
            break;
        }
        if column < offset + width + 3 {
            return None;
        }
        offset += width + 3;
    }
    // `offset` counts characters while slicing needs a byte index: the
    // line holds multibyte characters (the sort arrow, the separators).
    let byte_at = line
        .char_indices()
        .nth(offset as usize)
        .map_or(line.len(), |(i, _)| i);
    hint_key(line[byte_at..].split_once(": ")?.0)
}

pub(crate) fn hint_key(label: &str) -> Option<KeyEvent> {
    let code = match label {
        "q" => KeyCode::Char('q'),
        "tab" => KeyCode::Tab,
        "i" => KeyCode::Char('i'),
        "f3" => KeyCode::F(3),
        "f4" => KeyCode::F(4),
        "u" => KeyCode::Char('u'),
        "space" => KeyCode::Char(' '),
        "j/k" => KeyCode::Char('j'),
        "f" => KeyCode::Char('f'),
        "f5" => KeyCode::F(5),
        "enter" => KeyCode::Enter,
        "f9" => KeyCode::F(9),
        "f7/f8" => KeyCode::F(7),
        "a" => KeyCode::Char('a'),
        "d" => KeyCode::Char('d'),
        "n" => KeyCode::Char('n'),
        "o" => KeyCode::Char('o'),
        "t" => KeyCode::Char('t'),
        "g" => KeyCode::Char('g'),
        "H" => KeyCode::Char('H'),
        "p" => KeyCode::Char('p'),
        "I" => KeyCode::Char('I'),
        "A" => KeyCode::Char('A'),
        "e" => KeyCode::Char('e'),
        "l" => KeyCode::Char('l'),
        "s" => KeyCode::Char('s'),
        _ => return None,
    };
    Some(KeyEvent::from(code))
}

/// One mouse event on the process table: a left click selects the row it
/// lands on or sorts by the header column it points at; the wheel moves
/// the cursor. Clicks while a prompt or the menu is open are ignored, and
/// the setup and Apple Silicon screens have no table to click.
pub(crate) fn handle_mouse(
    ui: &mut Ui,
    kind: MouseEventKind,
    column: u16,
    row: u16,
    total: ratatui::layout::Rect,
) -> Option<KeyEvent> {
    if ui.screen == Screen::Setup
        || ui.menu.is_some()
        || ui.filter.is_some()
        || ui.search.is_some()
        || ui.help
        || ui.detail.is_some()
        || ui.trace.is_some()
    {
        return None;
    }
    // The sub-screens are tabs: their first row is the tab strip, and a
    // click on a label switches screens (clicking the active tab returns
    // to the process table, matching the keys' toggle behavior).
    if ui.screen != Screen::ProcessTable {
        if kind == MouseEventKind::Down(MouseButton::Left)
            && row == total.y
            && let Some(screen) = tab_at(ui, column)
        {
            ui.goto_screen(screen);
        }
        return None;
    }
    let (header, table) = split_table_area(ui, total);
    // The function bar is the header area's last row (the status line);
    // a click there replays the hint's key, like pressing the label.
    if header.y + header_height(ui) - 1 == row {
        return match kind {
            MouseEventKind::Down(MouseButton::Left) => status_hint_at(ui, column),
            _ => None,
        };
    }
    if row < table.y || row >= table.y + table.height {
        return None;
    }
    let local = row - table.y;
    match kind {
        MouseEventKind::Down(MouseButton::Left) => {
            if local == 1 {
                let procs = ui.ordered_rows();
                let show_io = procs_io_visible(&procs);
                let columns = Columns::plan(table.width, show_io, &ui.config.columns);
                if let Some(key) = columns.sort_key_at(column.saturating_sub(table.x), table.width)
                {
                    ui.sort_by(key);
                }
            } else if local >= 2 {
                let procs = ui.ordered_rows();
                let fold = table.height.saturating_sub(2) as usize;
                let cursor_index = procs.iter().position(|r| Some(r.process.pid) == ui.cursor);
                let offset = table_scroll(cursor_index, fold);
                ui.select_visible_row(local as usize - 2 + offset);
            }
        }
        MouseEventKind::ScrollUp => ui.select_prev(),
        MouseEventKind::ScrollDown => ui.select_next(),
        _ => {}
    }
    None
}
