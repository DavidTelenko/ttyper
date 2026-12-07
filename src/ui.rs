use crate::config::{DisplayMode, Theme};

use super::test::{results, Test, TestWord};

use crossterm::event::KeyCode;
use crossterm::event::KeyEvent;
use ratatui::{
    buffer::Buffer,
    layout::{Constraint, Direction, Layout, Rect},
    style::Style,
    symbols::Marker,
    text::{Line, Span, Text},
    widgets::{Axis, Block, Borders, Chart, Dataset, GraphType, Paragraph, Widget},
};
use results::Fraction;

// Convert CPS to WPM (clicks per second)
const WPM_PER_CPS: f64 = 12.0;

// Width of the moving average window for the WPM chart
const WPM_SMA_WIDTH: usize = 10;

#[derive(Clone)]
struct SizedBlock<'a> {
    block: Block<'a>,
    area: Rect,
}

impl SizedBlock<'_> {
    fn render(self, buf: &mut Buffer) {
        self.block.render(self.area, buf)
    }
}

trait UsedWidget: Widget {}
impl UsedWidget for Paragraph<'_> {}

trait DrawInner<T> {
    fn draw_inner(&self, content: T, buf: &mut Buffer);
}

impl DrawInner<&Line<'_>> for SizedBlock<'_> {
    fn draw_inner(&self, content: &Line, buf: &mut Buffer) {
        let inner = self.block.inner(self.area);
        buf.set_line(inner.x, inner.y, content, inner.width);
    }
}

impl<T: UsedWidget> DrawInner<T> for SizedBlock<'_> {
    fn draw_inner(&self, content: T, buf: &mut Buffer) {
        let inner = self.block.inner(self.area);
        content.render(inner, buf);
    }
}

pub trait ThemedWidget {
    fn render(self, area: Rect, buf: &mut Buffer, theme: &Theme);
}

pub struct Themed<'t, W: ?Sized> {
    theme: &'t Theme,
    widget: W,
}
impl<W: ThemedWidget> Widget for Themed<'_, W> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        self.widget.render(area, buf, self.theme)
    }
}
impl Theme {
    pub fn apply_to<W>(&self, widget: W) -> Themed<'_, W> {
        Themed {
            theme: self,
            widget,
        }
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct TapeRenderOptions {
    /// Override the column centered in the tape viewport (for cell-level smooth scrolling).
    pub scroll_col: Option<usize>,
    /// Leave the tape text cells blank when Kitty graphics renders the tape on top.
    pub suppress_tape_text: bool,
}

pub struct TestView<'a> {
    pub test: &'a Test,
    pub tape_options: TapeRenderOptions,
}

pub(crate) fn tape_viewport(area: Rect) -> Rect {
    let margin = if area.width >= 10 { 2 } else { 0 };
    Rect {
        x: area.x + margin,
        y: area.y + area.height / 2,
        width: area.width.saturating_sub(margin * 2),
        height: if area.height > 0 { 1 } else { 0 },
    }
}

pub(crate) fn hybrid_tape_viewport(area: Rect) -> Rect {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(3), Constraint::Min(6)])
        .split(area);
    Rect {
        x: chunks[0].x + 1,
        y: chunks[0].y + 1,
        width: chunks[0].width.saturating_sub(2),
        height: if chunks[0].height >= 3 { 1 } else { 0 },
    }
}

pub fn tape_cursor_position(area: Rect) -> (u16, u16) {
    let vp = tape_viewport(area);
    (vp.x + vp.width / 2, vp.y)
}

pub fn hybrid_cursor_position(area: Rect) -> (u16, u16) {
    let vp = hybrid_tape_viewport(area);
    (vp.x + vp.width / 2, vp.y)
}

impl ThemedWidget for &Test {
    fn render(self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        TestView {
            test: self,
            tape_options: TapeRenderOptions::default(),
        }
        .render(area, buf, theme);
    }
}

impl ThemedWidget for TestView<'_> {
    fn render(self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        buf.set_style(area, theme.default);

        match self.test.display_mode {
            DisplayMode::Tape => {
                render_tape_mode(self.test, area, buf, theme, self.tape_options);
            }
            DisplayMode::Hybrid => {
                render_hybrid_mode(self.test, area, buf, theme, self.tape_options);
            }
            DisplayMode::Default => {
                // Chunks
                let chunks = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([Constraint::Length(3), Constraint::Length(6)])
                    .split(area);

                // Sections
                let input = SizedBlock {
                    block: Block::default()
                        .title(Line::from(vec![Span::styled("Input", theme.title)]))
                        .borders(Borders::ALL)
                        .border_type(theme.border_type)
                        .border_style(theme.input_border),
                    area: chunks[0],
                };
                input.draw_inner(
                    &Line::from(self.test.words[self.test.current_word].progress.clone()),
                    buf,
                );
                input.render(buf);

                render_prompt_box(self.test, chunks[1], buf, theme);
            }
        }
    }
}

fn render_prompt_box(test: &Test, area: Rect, buf: &mut Buffer, theme: &Theme) {
    let inner_width = area.width.saturating_sub(2) as usize;
    let target_lines: Vec<Line> = if inner_width == 0 {
        Vec::new()
    } else {
        let words = words_to_spans(&test.words, test.current_word, theme);

        let mut lines: Vec<Line> = Vec::new();
        let mut current_line: Vec<Span> = Vec::new();
        let mut current_width = 0;
        for word in words {
            let word_width: usize = word.iter().map(|s| s.width()).sum();

            if current_width + word_width > inner_width {
                current_line.push(Span::raw("\n"));
                lines.push(Line::from(current_line.clone()));
                current_line.clear();
                current_width = 0;
            }

            current_line.extend(word);
            current_width += word_width;
        }
        lines.push(Line::from(current_line));

        lines
    };

    let target = Paragraph::new(target_lines).block(
        Block::default()
            .title(Span::styled("Prompt", theme.title))
            .borders(Borders::ALL)
            .border_type(theme.border_type)
            .border_style(theme.prompt_border),
    );
    target.render(area, buf);
}

fn render_hybrid_mode(
    test: &Test,
    area: Rect,
    buf: &mut Buffer,
    theme: &Theme,
    options: TapeRenderOptions,
) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(3), Constraint::Min(6)])
        .split(area);

    let tape_block = SizedBlock {
        block: Block::default()
            .title(Line::from(vec![Span::styled("Tape", theme.title)]))
            .borders(Borders::ALL)
            .border_type(theme.border_type)
            .border_style(theme.input_border),
        area: chunks[0],
    };

    let inner = tape_block.block.inner(chunks[0]);
    if inner.width > 0 && inner.height > 0 && !options.suppress_tape_text {
        let (spans, cursor_col) = build_tape_spans(&test.words, test.current_word, theme);
        let center_col = options.scroll_col.unwrap_or(cursor_col);
        let line = slice_tape_line(spans, center_col, inner.width as usize);
        tape_block.draw_inner(&line, buf);
    }
    tape_block.render(buf);

    render_prompt_box(test, chunks[1], buf, theme);
}

fn render_tape_mode(
    test: &Test,
    area: Rect,
    buf: &mut Buffer,
    theme: &Theme,
    options: TapeRenderOptions,
) {
    let vp = tape_viewport(area);
    if vp.width == 0 || vp.height == 0 {
        return;
    }

    // Subtle word progress counter centered above the tape
    if vp.y >= area.y + 2 {
        let counter = format!("{}/{}", test.current_word + 1, test.words.len());
        let counter_span = Span::styled(counter, theme.prompt_untyped);
        let counter_width = counter_span.width() as u16;
        let counter_x = vp.x + vp.width.saturating_sub(counter_width) / 2;
        buf.set_span(counter_x, vp.y - 2, &counter_span, vp.width);
    }

    if !options.suppress_tape_text {
        let (spans, cursor_col) = build_tape_spans(&test.words, test.current_word, theme);
        let center_col = options.scroll_col.unwrap_or(cursor_col);
        let line = slice_tape_line(spans, center_col, vp.width as usize);
        buf.set_line(vp.x, vp.y, &line, vp.width);
    }
}

pub(crate) fn build_tape_spans<'a>(
    words: &'a [TestWord],
    current_word: usize,
    theme: &'a Theme,
) -> (Vec<Span<'a>>, usize) {
    let mut spans = Vec::new();
    let mut cursor_col: usize = 0;

    for word in &words[..current_word] {
        let parts = split_typed_word(word);
        let word_spans = word_parts_to_spans(parts, theme);
        cursor_col += word_spans.iter().map(Span::width).sum::<usize>();
        spans.extend(word_spans);
    }

    let parts_current = split_current_word(&words[current_word]);
    let mut found_cursor = false;
    for (text, status) in parts_current {
        let style = status_to_style(status, theme);
        let span = Span::styled(text, style);
        if status == Status::Cursor {
            found_cursor = true;
        } else if !found_cursor {
            cursor_col += span.width();
        }
        spans.push(span);
    }

    if current_word + 1 < words.len() || !found_cursor {
        let space_style = if !found_cursor {
            status_to_style(Status::Cursor, theme)
        } else {
            theme.prompt_untyped
        };
        spans.push(Span::styled(" ", space_style));
    }

    for (idx, word) in words[current_word + 1..].iter().enumerate() {
        spans.push(Span::styled(word.text.clone(), theme.prompt_untyped));
        if current_word + 1 + idx + 1 < words.len() {
            spans.push(Span::styled(" ", theme.prompt_untyped));
        }
    }

    (spans, cursor_col)
}

fn slice_tape_line<'a>(
    spans: Vec<Span<'a>>,
    cursor_col: usize,
    viewport_width: usize,
) -> Line<'a> {
    if viewport_width == 0 {
        return Line::default();
    }

    let center_offset = viewport_width / 2;
    let mut result_spans: Vec<Span<'a>> = Vec::new();
    let mut emitted_cols: usize = 0;

    let skip_cols = if cursor_col < center_offset {
        let pad = center_offset - cursor_col;
        result_spans.push(Span::raw(" ".repeat(pad)));
        emitted_cols += pad;
        0
    } else {
        cursor_col - center_offset
    };

    let mut tape_col: usize = 0;
    for span in spans {
        if emitted_cols >= viewport_width {
            break;
        }
        let style = span.style;
        let mut chunk = String::new();
        for g in span.styled_graphemes(Style::default()) {
            let w = Span::raw(g.symbol).width();
            if tape_col + w <= skip_cols {
                tape_col += w;
                continue;
            }
            if tape_col < skip_cols {
                let visible_part = (tape_col + w) - skip_cols;
                let pad = visible_part.min(viewport_width.saturating_sub(emitted_cols));
                if pad > 0 {
                    if !chunk.is_empty() {
                        result_spans.push(Span::styled(std::mem::take(&mut chunk), style));
                    }
                    result_spans.push(Span::raw(" ".repeat(pad)));
                    emitted_cols += pad;
                }
                tape_col += w;
                continue;
            }
            if emitted_cols + w > viewport_width {
                emitted_cols = viewport_width;
                break;
            }
            chunk.push_str(g.symbol);
            tape_col += w;
            emitted_cols += w;
        }
        if !chunk.is_empty() {
            result_spans.push(Span::styled(chunk, style));
        }
    }

    Line::from(result_spans)
}

fn words_to_spans<'a>(
    words: &'a [TestWord],
    current_word: usize,
    theme: &'a Theme,
) -> Vec<Vec<Span<'a>>> {
    let mut spans = Vec::new();

    for word in &words[..current_word] {
        let parts = split_typed_word(word);
        spans.push(word_parts_to_spans(parts, theme));
    }

    let parts_current = split_current_word(&words[current_word]);
    spans.push(word_parts_to_spans(parts_current, theme));

    for word in &words[current_word + 1..] {
        let parts = vec![(word.text.clone(), Status::Untyped)];
        spans.push(word_parts_to_spans(parts, theme));
    }
    spans
}

#[derive(PartialEq, Clone, Copy, Debug)]
enum Status {
    Correct,
    Incorrect,
    CurrentUntyped,
    CurrentCorrect,
    CurrentIncorrect,
    Cursor,
    Untyped,
    Overtyped,
}

fn split_current_word(word: &TestWord) -> Vec<(String, Status)> {
    let mut parts = Vec::new();
    let mut cur_string = String::new();
    let mut cur_status = Status::Untyped;

    let mut progress = word.progress.chars();
    for tc in word.text.chars() {
        let p = progress.next();
        let status = match p {
            None => Status::CurrentUntyped,
            Some(c) => match c {
                c if c == tc => Status::CurrentCorrect,
                _ => Status::CurrentIncorrect,
            },
        };

        if status == cur_status {
            cur_string.push(tc);
        } else {
            if !cur_string.is_empty() {
                parts.push((cur_string, cur_status));
                cur_string = String::new();
            }
            cur_string.push(tc);
            cur_status = status;

            // first currentuntyped is cursor
            if status == Status::CurrentUntyped {
                parts.push((cur_string, Status::Cursor));
                cur_string = String::new();
            }
        }
    }
    if !cur_string.is_empty() {
        parts.push((cur_string, cur_status));
    }
    let overtyped = progress.collect::<String>();
    if !overtyped.is_empty() {
        parts.push((overtyped, Status::Overtyped));
    }
    parts
}

fn split_typed_word(word: &TestWord) -> Vec<(String, Status)> {
    let mut parts = Vec::new();
    let mut cur_string = String::new();
    let mut cur_status = Status::Untyped;

    let mut progress = word.progress.chars();
    for tc in word.text.chars() {
        let p = progress.next();
        let status = match p {
            None => Status::Untyped,
            Some(c) => match c {
                c if c == tc => Status::Correct,
                _ => Status::Incorrect,
            },
        };

        if status == cur_status {
            cur_string.push(tc);
        } else {
            if !cur_string.is_empty() {
                parts.push((cur_string, cur_status));
                cur_string = String::new();
            }
            cur_string.push(tc);
            cur_status = status;
        }
    }
    if !cur_string.is_empty() {
        parts.push((cur_string, cur_status));
    }

    let overtyped = progress.collect::<String>();
    if !overtyped.is_empty() {
        parts.push((overtyped, Status::Overtyped));
    }
    parts
}

fn status_to_style(status: Status, theme: &Theme) -> Style {
    match status {
        Status::Correct => theme.prompt_correct,
        Status::Incorrect => theme.prompt_incorrect,
        Status::Untyped => theme.prompt_untyped,
        Status::CurrentUntyped => theme.prompt_current_untyped,
        Status::CurrentCorrect => theme.prompt_current_correct,
        Status::CurrentIncorrect => theme.prompt_current_incorrect,
        Status::Cursor => theme.prompt_current_untyped.patch(theme.prompt_cursor),
        Status::Overtyped => theme.prompt_incorrect,
    }
}

fn word_parts_to_spans(parts: Vec<(String, Status)>, theme: &Theme) -> Vec<Span<'_>> {
    let mut spans = Vec::new();
    for (text, status) in parts {
        let style = status_to_style(status, theme);
        spans.push(Span::styled(text, style));
    }
    spans.push(Span::styled(" ", theme.prompt_untyped));
    spans
}

impl ThemedWidget for &results::Results {
    fn render(self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        buf.set_style(area, theme.default);

        // Chunks
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(1), Constraint::Length(1)])
            .split(area);
        let res_chunks = Layout::default()
            .direction(Direction::Vertical)
            .margin(1) // Graph looks tremendously better with just a little margin
            .constraints([Constraint::Ratio(1, 3), Constraint::Ratio(2, 3)])
            .split(chunks[0]);
        let info_chunks = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Ratio(1, 2), Constraint::Ratio(1, 2)])
            .split(res_chunks[0]);

        let msg = if self.missed_words.is_empty() {
            "Press 'q' to quit or 'r' for another test"
        } else {
            "Press 'q' to quit, 'r' for another test or 'p' to practice missed words"
        };

        let exit = Span::styled(msg, theme.results_restart_prompt);
        buf.set_span(chunks[1].x, chunks[1].y, &exit, chunks[1].width);

        // Sections
        let mut overview_text = Text::styled("", theme.results_overview);
        overview_text.extend([
            Line::from(format!(
                "Adjusted WPM: {:.1}",
                self.timing.overall_cps * WPM_PER_CPS * f64::from(self.accuracy.overall)
            )),
            Line::from(format!(
                "Accuracy: {:.1}%",
                f64::from(self.accuracy.overall) * 100f64
            )),
            Line::from(format!(
                "Raw WPM: {:.1}",
                self.timing.overall_cps * WPM_PER_CPS
            )),
            Line::from(format!("Correct Keypresses: {}", self.accuracy.overall)),
        ]);
        let overview = Paragraph::new(overview_text).block(
            Block::default()
                .title(Span::styled("Overview", theme.title))
                .borders(Borders::ALL)
                .border_type(theme.border_type)
                .border_style(theme.results_overview_border),
        );
        overview.render(info_chunks[0], buf);

        let mut worst_keys: Vec<(&KeyEvent, &Fraction)> = self
            .accuracy
            .per_key
            .iter()
            .filter(|(key, _)| matches!(key.code, KeyCode::Char(_)))
            .collect();
        worst_keys.sort_unstable_by_key(|x| x.1);

        let mut worst_text = Text::styled("", theme.results_worst_keys);
        worst_text.extend(
            worst_keys
                .iter()
                .filter_map(|(key, acc)| {
                    if let KeyCode::Char(character) = key.code {
                        let key_accuracy = f64::from(**acc) * 100.0;
                        if key_accuracy != 100.0 {
                            Some(format!("- {} at {:.1}% accuracy", character, key_accuracy))
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                })
                .take(5)
                .map(Line::from),
        );
        let worst = Paragraph::new(worst_text).block(
            Block::default()
                .title(Span::styled("Worst Keys", theme.title))
                .borders(Borders::ALL)
                .border_type(theme.border_type)
                .border_style(theme.results_worst_keys_border),
        );
        worst.render(info_chunks[1], buf);

        let wpm_sma: Vec<(f64, f64)> = self
            .timing
            .per_event
            .windows(WPM_SMA_WIDTH)
            .enumerate()
            .map(|(i, window)| {
                (
                    (i + WPM_SMA_WIDTH) as f64,
                    window.len() as f64 / window.iter().copied().sum::<f64>() * WPM_PER_CPS,
                )
            })
            .collect();

        // Render the chart if possible
        if !wpm_sma.is_empty() {
            let wpm_sma_min = wpm_sma
                .iter()
                .map(|(_, x)| x)
                .fold(f64::INFINITY, |a, &b| a.min(b));
            let wpm_sma_max = wpm_sma
                .iter()
                .map(|(_, x)| x)
                .fold(f64::NEG_INFINITY, |a, &b| a.max(b));

            let wpm_datasets = vec![Dataset::default()
                .name("WPM")
                .marker(Marker::Braille)
                .graph_type(GraphType::Line)
                .style(theme.results_chart)
                .data(&wpm_sma)];

            let y_label_min = wpm_sma_min as u16;
            let y_label_max = (wpm_sma_max as u16).max(y_label_min + 6);

            let wpm_chart = Chart::new(wpm_datasets)
                .block(Block::default().title(vec![Span::styled("Chart", theme.title)]))
                .x_axis(
                    Axis::default()
                        .title(Span::styled("Keypresses", theme.results_chart_x))
                        .bounds([0.0, self.timing.per_event.len() as f64]),
                )
                .y_axis(
                    Axis::default()
                        .title(Span::styled(
                            "WPM (10-keypress rolling average)",
                            theme.results_chart_y,
                        ))
                        .bounds([wpm_sma_min, wpm_sma_max])
                        .labels(
                            (y_label_min..y_label_max)
                                .step_by(5)
                                .map(|n| Span::raw(format!("{}", n)))
                                .collect(),
                        ),
                );
            wpm_chart.render(res_chunks[1], buf);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    mod split_words {
        use super::Status::*;
        use super::*;

        struct TestCase {
            word: &'static str,
            progress: &'static str,
            expected: Vec<(&'static str, Status)>,
        }

        fn setup(test_case: TestCase) -> (TestWord, Vec<(String, Status)>) {
            let mut word = TestWord::from(test_case.word);
            word.progress = test_case.progress.to_string();

            let expected = test_case
                .expected
                .iter()
                .map(|(s, v)| (s.to_string(), *v))
                .collect::<Vec<_>>();

            (word, expected)
        }

        #[test]
        fn typed_words_split() {
            let cases = vec![
                TestCase {
                    word: "monkeytype",
                    progress: "monkeytype",
                    expected: vec![("monkeytype", Correct)],
                },
                TestCase {
                    word: "monkeytype",
                    progress: "monkeXtype",
                    expected: vec![("monke", Correct), ("y", Incorrect), ("type", Correct)],
                },
                TestCase {
                    word: "monkeytype",
                    progress: "monkeas",
                    expected: vec![("monke", Correct), ("yt", Incorrect), ("ype", Untyped)],
                },
            ];

            for case in cases {
                let (word, expected) = setup(case);
                let got = split_typed_word(&word);
                assert_eq!(got, expected);
            }
        }

        #[test]
        fn current_word_split() {
            let cases = vec![
                TestCase {
                    word: "monkeytype",
                    progress: "monkeytype",
                    expected: vec![("monkeytype", CurrentCorrect)],
                },
                TestCase {
                    word: "monkeytype",
                    progress: "monke",
                    expected: vec![
                        ("monke", CurrentCorrect),
                        ("y", Cursor),
                        ("type", CurrentUntyped),
                    ],
                },
                TestCase {
                    word: "monkeytype",
                    progress: "monkeXt",
                    expected: vec![
                        ("monke", CurrentCorrect),
                        ("y", CurrentIncorrect),
                        ("t", CurrentCorrect),
                        ("y", Cursor),
                        ("pe", CurrentUntyped),
                    ],
                },
            ];

            for case in cases {
                let (word, expected) = setup(case);
                let got = split_current_word(&word);
                assert_eq!(got, expected);
            }
        }
    }

    mod tape_mode {
        use super::*;

        fn render_tape_row(test: &Test, width: u16, height: u16) -> (Buffer, u16, u16) {
            let area = Rect::new(0, 0, width, height);
            let mut buf = Buffer::empty(area);
            let theme = Theme::default();
            theme.apply_to(test).render(area, &mut buf);
            let (cx, cy) = tape_cursor_position(area);
            (buf, cx, cy)
        }

        fn row_string(buf: &Buffer, y: u16, width: u16) -> String {
            (0..width)
                .map(|x| buf.get(x, y).symbol().to_string())
                .collect()
        }

        #[test]
        fn starts_with_first_letter_at_center_and_shifts_each_letter() {
            let mut test = Test::new(
                vec!["hello".into(), "world".into()],
                true,
                false,
                true,
                DisplayMode::Tape,
            );

            // Before typing: 'h' is at center
            let (buf, cx, cy) = render_tape_row(&test, 24, 7);
            assert_eq!(buf.get(cx, cy).symbol(), "h");
            assert_eq!(buf.get(cx + 1, cy).symbol(), "e");
            assert_eq!(buf.get(cx - 1, cy).symbol(), " ");

            // Type 'h': 'h' shifts left of center, 'e' moves to center
            test.words[0].progress = "h".into();
            let (buf, cx, cy) = render_tape_row(&test, 24, 7);
            assert_eq!(buf.get(cx - 1, cy).symbol(), "h");
            assert_eq!(buf.get(cx, cy).symbol(), "e");
            assert_eq!(buf.get(cx + 1, cy).symbol(), "l");

            // Finish typing "hello": trailing space is at center, "hello" is to its left
            test.words[0].progress = "hello".into();
            let (buf, cx, cy) = render_tape_row(&test, 24, 7);
            assert_eq!(buf.get(cx, cy).symbol(), " ");
            assert_eq!(buf.get(cx - 5, cy).symbol(), "h");
            assert_eq!(buf.get(cx - 1, cy).symbol(), "o");
            assert_eq!(buf.get(cx + 1, cy).symbol(), "w");

            // Overtype "hellox": 'x' is left of center, trailing space stays at center
            test.words[0].progress = "hellox".into();
            let (buf, cx, cy) = render_tape_row(&test, 24, 7);
            assert_eq!(buf.get(cx, cy).symbol(), " ");
            assert_eq!(buf.get(cx - 1, cy).symbol(), "x");
            assert_eq!(buf.get(cx - 6, cy).symbol(), "h");
            assert_eq!(buf.get(cx + 1, cy).symbol(), "w");

            // Advance to next word "world": 'w' is now at center
            test.words[0].progress = "hello".into();
            test.current_word = 1;
            let (buf, cx, cy) = render_tape_row(&test, 24, 7);
            assert_eq!(buf.get(cx, cy).symbol(), "w");
            assert_eq!(buf.get(cx - 1, cy).symbol(), " ");
            assert_eq!(buf.get(cx - 6, cy).symbol(), "h");
        }

        #[test]
        fn scrolls_past_left_edge_when_tape_exceeds_half_width() {
            let mut test = Test::new(
                vec![
                    "alpha".into(),
                    "bravo".into(),
                    "charlie".into(),
                    "delta".into(),
                ],
                true,
                false,
                true,
                DisplayMode::Tape,
            );
            test.words[0].progress = "alpha".into();
            test.words[1].progress = "bravo".into();
            test.words[2].progress = "char".into();
            test.current_word = 2;

            let (buf, cx, cy) = render_tape_row(&test, 20, 5);
            assert_eq!(buf.get(cx, cy).symbol(), "l");
            assert_eq!(buf.get(cx - 1, cy).symbol(), "r");
            assert_eq!(buf.get(cx + 1, cy).symbol(), "i");
            let rendered = row_string(&buf, cy, 20);
            assert!(rendered.contains("charlie"));
        }

        #[test]
        fn handles_wide_unicode_characters_without_misalignment() {
            let mut test = Test::new(
                vec!["한글".into(), "테스트".into()],
                true,
                false,
                true,
                DisplayMode::Tape,
            );
            test.words[0].progress = "한".into();

            let (buf, cx, cy) = render_tape_row(&test, 20, 5);
            assert_eq!(buf.get(cx, cy).symbol(), "글");
            assert_eq!(buf.get(cx - 2, cy).symbol(), "한");
        }

        #[test]
        fn handles_tiny_terminal_without_panicking() {
            let test = Test::new(vec!["hello".into()], true, false, true, DisplayMode::Tape);
            for (w, h) in [(0, 0), (1, 1), (4, 2), (9, 3)] {
                let _ = render_tape_row(&test, w, h);
            }
        }

        #[test]
        fn hybrid_mode_renders_tape_on_top_and_prompt_below() {
            let mut test = Test::new(
                vec!["hello".into(), "world".into(), "rust".into()],
                true,
                false,
                true,
                DisplayMode::Hybrid,
            );
            test.words[0].progress = "he".into();

            let area = Rect::new(0, 0, 40, 12);
            let mut buf = Buffer::empty(area);
            let theme = Theme::default();
            theme.apply_to(&test).render(area, &mut buf);

            // Top box has Tape title and centered cursor on 'l'
            let top_border = row_string(&buf, 0, 40);
            assert!(top_border.contains("Tape"));

            let (cx, cy) = hybrid_cursor_position(area);
            assert_eq!(cy, 1);
            assert_eq!(buf.get(cx - 2, cy).symbol(), "h");
            assert_eq!(buf.get(cx - 1, cy).symbol(), "e");
            assert_eq!(buf.get(cx, cy).symbol(), "l");

            // Bottom box has Prompt title and shows all words
            let prompt_border = row_string(&buf, 3, 40);
            assert!(prompt_border.contains("Prompt"));
            let prompt_row = row_string(&buf, 4, 40);
            assert!(prompt_row.contains("hello world rust"));
        }

        #[test]
        fn hybrid_mode_handles_tiny_terminal_without_panicking() {
            let test = Test::new(vec!["hello".into()], true, false, true, DisplayMode::Hybrid);
            let theme = Theme::default();
            for (w, h) in [(0, 0), (1, 1), (4, 4), (9, 6)] {
                let area = Rect::new(0, 0, w, h);
                let mut buf = Buffer::empty(area);
                theme.apply_to(&test).render(area, &mut buf);
            }
        }

        #[test]
        fn tape_render_options_supports_custom_scroll_col_and_text_suppression() {
            let mut test = Test::new(
                vec!["hello".into(), "world".into()],
                true,
                false,
                true,
                DisplayMode::Tape,
            );
            test.words[0].progress = "hello".into();
            test.current_word = 1; // logical cursor_col is 6 ('w')

            let area = Rect::new(0, 0, 24, 7);
            let theme = Theme::default();
            let (cx, cy) = tape_cursor_position(area);

            // Render at intermediate scroll_col = 2 ('l' of "hello" centered)
            let mut buf = Buffer::empty(area);
            theme
                .apply_to(TestView {
                    test: &test,
                    tape_options: TapeRenderOptions {
                        scroll_col: Some(2),
                        suppress_tape_text: false,
                    },
                })
                .render(area, &mut buf);
            assert_eq!(buf.get(cx, cy).symbol(), "l");

            // Render with suppress_tape_text = true: tape row stays blank
            let mut suppressed = Buffer::empty(area);
            theme
                .apply_to(TestView {
                    test: &test,
                    tape_options: TapeRenderOptions {
                        scroll_col: None,
                        suppress_tape_text: true,
                    },
                })
                .render(area, &mut suppressed);
            assert_eq!(suppressed.get(cx, cy).symbol(), " ");
        }
    }
}
