mod config;
mod kitty;
mod smooth;
mod test;
mod ui;

use config::{Config, DisplayMode};
use kitty::{KittyCapabilities, KittyTapeRenderer};
use smooth::SmoothScroller;
use test::{results::Results, Test};
use ui::{TapeRenderOptions, TestView};

use clap::{CommandFactory, Parser, Subcommand};
use clap_complete::{generate, Shell};
use crossterm::{
    self, cursor,
    event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
    execute, terminal,
};
use rand::{seq::SliceRandom, thread_rng};
use ratatui::{
    backend::CrosstermBackend,
    layout::{Constraint, Direction, Layout},
    terminal::Terminal,
};
use rust_embed::RustEmbed;
use std::{
    ffi::OsString,
    fs,
    io::{self, BufRead},
    num,
    path::PathBuf,
    str,
    time::{Duration, Instant},
};

#[derive(RustEmbed)]
#[folder = "resources/runtime"]
struct Resources;

#[derive(Debug, Parser)]
#[command(about, version)]
struct Opt {
    /// Read test contents from the specified file, or "-" for stdin
    #[arg(value_name = "PATH")]
    contents: Option<PathBuf>,

    #[arg(short, long)]
    debug: bool,

    /// Specify word count
    #[arg(short, long, value_name = "N", default_value = "50")]
    words: num::NonZeroUsize,

    /// Use config file
    #[arg(short, long, value_name = "PATH")]
    config: Option<PathBuf>,

    /// Specify test language in file
    #[arg(long, value_name = "PATH")]
    language_file: Option<PathBuf>,

    /// Specify test language
    #[arg(short, long, value_name = "LANG")]
    language: Option<String>,

    /// List installed languages
    #[arg(long)]
    list_languages: bool,

    /// Disable backtracking to completed words
    #[arg(long)]
    no_backtrack: bool,

    /// Enable sudden death mode to restart on first error
    #[arg(long)]
    sudden_death: bool,

    /// Disable backspace
    #[arg(long)]
    no_backspace: bool,

    /// Enable Monkeytype-style tape mode (single-line centered scrolling)
    #[arg(short, long, conflicts_with = "hybrid")]
    tape: bool,

    /// Enable hybrid mode (scrolling tape on top, all words below)
    #[arg(long, conflicts_with = "tape")]
    hybrid: bool,

    /// Disable smooth scrolling in tape and hybrid modes
    #[arg(long)]
    no_smooth_scroll: bool,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Generate shell completions
    Completions {
        /// Shell to generate completions for
        shell: Shell,
    },
}

impl Opt {
    fn gen_contents(&self) -> Option<Vec<String>> {
        match &self.contents {
            Some(path) => {
                let lines: Vec<String> = if path.as_os_str() == "-" {
                    std::io::stdin()
                        .lock()
                        .lines()
                        .map_while(Result::ok)
                        .collect()
                } else {
                    let file = fs::File::open(path).expect("Error reading language file.");
                    io::BufReader::new(file)
                        .lines()
                        .map_while(Result::ok)
                        .collect()
                };

                Some(lines.iter().map(String::from).collect())
            }
            None => {
                let lang_name = self
                    .language
                    .clone()
                    .unwrap_or_else(|| self.config().default_language);

                let bytes: Vec<u8> = self
                    .language_file
                    .as_ref()
                    .map(fs::read)
                    .and_then(Result::ok)
                    .or_else(|| fs::read(self.language_dir().join(&lang_name)).ok())
                    .or_else(|| {
                        Resources::get(&format!("language/{}", &lang_name))
                            .map(|f| f.data.into_owned())
                    })?;

                let mut rng = thread_rng();

                let mut language: Vec<&str> = str::from_utf8(&bytes)
                    .expect("Language file had non-utf8 encoding.")
                    .lines()
                    .collect();
                language.shuffle(&mut rng);

                let mut contents: Vec<_> = language
                    .into_iter()
                    .cycle()
                    .take(self.words.get())
                    .map(ToOwned::to_owned)
                    .collect();
                contents.shuffle(&mut rng);

                Some(contents)
            }
        }
    }

    /// Configuration
    fn config(&self) -> Config {
        fs::read(
            self.config
                .clone()
                .unwrap_or_else(|| self.config_dir().join("config.toml")),
        )
        .map(|bytes| {
            toml::from_str(str::from_utf8(&bytes).unwrap_or_default())
                .expect("Configuration was ill-formed.")
        })
        .unwrap_or_default()
    }

    /// Installed languages under config directory
    fn languages(&self) -> io::Result<impl Iterator<Item = OsString>> {
        let builtin = Resources::iter().filter_map(|name| {
            name.strip_prefix("language/")
                .map(ToOwned::to_owned)
                .map(OsString::from)
        });

        let configured = self
            .language_dir()
            .read_dir()
            .into_iter()
            .flatten()
            .map_while(Result::ok)
            .map(|e| e.file_name());

        Ok(builtin.chain(configured))
    }

    /// Config directory
    fn config_dir(&self) -> PathBuf {
        dirs::config_dir()
            .expect("Failed to find config directory.")
            .join("ttyper")
    }

    /// Language directory under config directory
    fn language_dir(&self) -> PathBuf {
        self.config_dir().join("language")
    }
}

enum State {
    Test(Test),
    Results(Results),
}

fn tape_viewport_for_mode(
    display_mode: DisplayMode,
    area: ratatui::layout::Rect,
) -> Option<ratatui::layout::Rect> {
    match display_mode {
        DisplayMode::Tape => Some(ui::tape_viewport(area)),
        DisplayMode::Hybrid => Some(ui::hybrid_tape_viewport(area)),
        DisplayMode::Default => None,
    }
}

impl State {
    fn render_into<B: ratatui::backend::Backend>(
        &self,
        terminal: &mut Terminal<B>,
        config: &Config,
        tape_options: TapeRenderOptions,
    ) -> io::Result<()> {
        match self {
            State::Test(test) => {
                terminal.draw(|f| {
                    let area = f.size();
                    f.render_widget(
                        config.theme.apply_to(TestView { test, tape_options }),
                        area,
                    );

                    // Position cursor for IME composition support (skip in Kitty pixel mode
                    // so ratatui doesn't re-show the hardware cursor and make it jump)
                    if !tape_options.suppress_tape_text {
                        match test.display_mode {
                            DisplayMode::Tape => {
                                let (cursor_x, cursor_y) = ui::tape_cursor_position(area);
                                f.set_cursor(cursor_x, cursor_y);
                            }
                            DisplayMode::Hybrid => {
                                let (cursor_x, cursor_y) = ui::hybrid_cursor_position(area);
                                f.set_cursor(cursor_x, cursor_y);
                            }
                            DisplayMode::Default => {
                                let chunks = Layout::default()
                                    .direction(Direction::Vertical)
                                    .constraints([Constraint::Length(3), Constraint::Length(6)])
                                    .split(area);
                                let inner_x = chunks[0].x + 1;
                                let inner_y = chunks[0].y + 1;
                                let progress_width = ratatui::text::Line::from(
                                    test.words[test.current_word].progress.as_str(),
                                )
                                .width() as u16;
                                let max_cursor_x = chunks[0].right().saturating_sub(2);
                                f.set_cursor((inner_x + progress_width).min(max_cursor_x), inner_y);
                            }
                        }
                    }
                })?;
            }
            State::Results(results) => {
                terminal.draw(|f| {
                    f.render_widget(config.theme.apply_to(results), f.size());
                })?;
            }
        }
        Ok(())
    }
}

fn main() -> io::Result<()> {
    let opt = Opt::parse();
    if opt.debug {
        dbg!(&opt);
    }

    let config = opt.config();
    if opt.debug {
        dbg!(&config);
    }

    if let Some(Command::Completions { shell }) = opt.command {
        generate(shell, &mut Opt::command(), "ttyper", &mut io::stdout());
        return Ok(());
    }

    if opt.list_languages {
        opt.languages()
            .unwrap()
            .for_each(|name| println!("{}", name.to_str().expect("Ill-formatted language name.")));

        return Ok(());
    }

    let backend = CrosstermBackend::new(io::stdout());
    let mut terminal = Terminal::new(backend)?;
    let contents = opt
        .gen_contents()
        .expect("Couldn't get test contents. Make sure the specified language actually exists.");

    if contents.is_empty() {
        eprintln!("Error: the provided file or language contains no words to type.");
        eprintln!("If you specified a file, make sure it isn't empty.");
        std::process::exit(1);
    }

    terminal::enable_raw_mode()?;
    execute!(
        io::stdout(),
        cursor::Hide,
        cursor::SavePosition,
        terminal::EnterAlternateScreen,
    )?;
    terminal.clear()?;

    let display_mode = if opt.hybrid {
        DisplayMode::Hybrid
    } else if opt.tape {
        DisplayMode::Tape
    } else {
        config.effective_display_mode()
    };

    let smooth_scroll_enabled = config.smooth_scroll
        && !opt.no_smooth_scroll
        && matches!(display_mode, DisplayMode::Tape | DisplayMode::Hybrid);

    let (mut kitty_renderer, smooth_scroll_debug) = if smooth_scroll_enabled {
        match KittyCapabilities::probe() {
            Ok(caps) => {
                let info = format!(
                    "pixel-level Kitty graphics (cell={}x{}, tmux={})",
                    caps.cell_size.width, caps.cell_size.height, caps.in_tmux
                );
                match KittyTapeRenderer::try_new(caps, config.tape_font.as_deref()) {
                    Some(renderer) => (Some(renderer), info),
                    None => (
                        None,
                        "cell-level fallback (Kitty supported, but failed to load monospace font)"
                            .to_string(),
                    ),
                }
            }
            Err(reason) => (None, format!("cell-level fallback ({reason})")),
        }
    } else {
        (None, "disabled".to_string())
    };

    let mut scroller = SmoothScroller::new(config.smooth_scroll_speed);

    let mut state = State::Test(Test::new(
        contents,
        !opt.no_backtrack,
        opt.sudden_death,
        !opt.no_backspace,
        display_mode,
    ));

    let make_tape_options = |scroller: &SmoothScroller, has_kitty: bool| -> TapeRenderOptions {
        if has_kitty {
            TapeRenderOptions {
                scroll_col: None,
                suppress_tape_text: true,
            }
        } else if smooth_scroll_enabled {
            TapeRenderOptions {
                scroll_col: Some(scroller.current_col.round().max(0.0) as usize),
                suppress_tape_text: false,
            }
        } else {
            TapeRenderOptions::default()
        }
    };

    state.render_into(
        &mut terminal,
        &config,
        make_tape_options(&scroller, kitty_renderer.is_some()),
    )?;
    if let (State::Test(ref test), Some(ref mut renderer)) = (&state, &mut kitty_renderer) {
        if let Some(vp) = tape_viewport_for_mode(test.display_mode, terminal.size()?) {
            let (spans, cursor_col) =
                ui::build_tape_spans(&test.words, test.current_word, &config.theme);
            renderer.update_content(
                &mut io::stdout(),
                &spans,
                vp,
                cursor_col as f64,
                scroller.current_col,
            )?;
        }
    }

    'main: loop {
        let mut events = Vec::new();
        let animating =
            smooth_scroll_enabled && matches!(state, State::Test(_)) && scroller.is_animating();

        if animating {
            if event::poll(Duration::from_millis(8))? {
                events.push(event::read()?);
                while event::poll(Duration::ZERO)? {
                    events.push(event::read()?);
                }
            }
        } else {
            events.push(event::read()?);
        }

        let mut content_changed = false;

        for event in events {
            // handle exit controls
            match event {
                Event::Key(KeyEvent {
                    code: KeyCode::Char('c'),
                    kind: KeyEventKind::Press,
                    modifiers: KeyModifiers::CONTROL,
                    ..
                }) => break 'main,
                Event::Key(KeyEvent {
                    code: KeyCode::Esc,
                    kind: KeyEventKind::Press,
                    modifiers: KeyModifiers::NONE,
                    ..
                }) => match state {
                    State::Test(ref test) => {
                        if let Some(ref mut renderer) = kitty_renderer {
                            renderer.clear(&mut io::stdout())?;
                        }
                        scroller.snap_to(0.0, Instant::now());
                        state = State::Results(Results::from(test));
                        content_changed = true;
                        continue;
                    }
                    State::Results(_) => break 'main,
                },
                Event::Resize(_, _) => {
                    if let Some(ref mut renderer) = kitty_renderer {
                        renderer.invalidate();
                    }
                    content_changed = true;
                }
                _ => {}
            }

            match state {
                State::Test(ref mut test) => {
                    if let Event::Key(key) = event {
                        test.handle_key(key);
                        content_changed = true;
                        if test.complete {
                            if let Some(ref mut renderer) = kitty_renderer {
                                renderer.clear(&mut io::stdout())?;
                            }
                            scroller.snap_to(0.0, Instant::now());
                            state = State::Results(Results::from(&*test));
                        } else if smooth_scroll_enabled {
                            let now = Instant::now();
                            let (_, cursor_col) = ui::build_tape_spans(
                                &test.words,
                                test.current_word,
                                &config.theme,
                            );
                            if test.current_word == 0 && test.words[0].events.is_empty() {
                                scroller.snap_to(cursor_col as f64, now);
                            } else {
                                scroller.set_target(cursor_col as f64, now);
                            }
                        }
                    }
                }
                State::Results(ref result) => match event {
                    Event::Key(KeyEvent {
                        code: KeyCode::Char('r'),
                        kind: KeyEventKind::Press,
                        modifiers: KeyModifiers::NONE,
                        ..
                    }) => {
                        let new_contents = opt.gen_contents().expect(
                            "Couldn't get test contents. Make sure the specified language actually exists.",
                        );
                        if new_contents.is_empty() {
                            continue;
                        }
                        scroller.snap_to(0.0, Instant::now());
                        state = State::Test(Test::new(
                            new_contents,
                            !opt.no_backtrack,
                            opt.sudden_death,
                            !opt.no_backspace,
                            display_mode,
                        ));
                        content_changed = true;
                    }
                    Event::Key(KeyEvent {
                        code: KeyCode::Char('p'),
                        kind: KeyEventKind::Press,
                        modifiers: KeyModifiers::NONE,
                        ..
                    }) => {
                        if result.missed_words.is_empty() {
                            continue;
                        }
                        // repeat each missed word 5 times
                        let mut practice_words: Vec<String> = (result.missed_words)
                            .iter()
                            .flat_map(|w| vec![w.clone(); 5])
                            .collect();
                        practice_words.shuffle(&mut thread_rng());
                        scroller.snap_to(0.0, Instant::now());
                        state = State::Test(Test::new(
                            practice_words,
                            !opt.no_backtrack,
                            opt.sudden_death,
                            !opt.no_backspace,
                            display_mode,
                        ));
                        content_changed = true;
                    }
                    Event::Key(KeyEvent {
                        code: KeyCode::Char('q'),
                        kind: KeyEventKind::Press,
                        modifiers: KeyModifiers::NONE,
                        ..
                    }) => break 'main,
                    _ => {}
                },
            }
        }

        let snap_threshold = kitty_renderer
            .as_ref()
            .map(|r| 0.5 / r.cell_width().max(1) as f64)
            .unwrap_or(0.05);

        if content_changed {
            if smooth_scroll_enabled && matches!(state, State::Test(_)) {
                scroller.tick(Instant::now(), snap_threshold);
            }
            state.render_into(
                &mut terminal,
                &config,
                make_tape_options(&scroller, kitty_renderer.is_some()),
            )?;
            if let (State::Test(ref test), Some(ref mut renderer)) = (&state, &mut kitty_renderer)
            {
                if let Some(vp) = tape_viewport_for_mode(test.display_mode, terminal.size()?) {
                    let (spans, cursor_col) =
                        ui::build_tape_spans(&test.words, test.current_word, &config.theme);
                    renderer.update_content(
                        &mut io::stdout(),
                        &spans,
                        vp,
                        cursor_col as f64,
                        scroller.current_col,
                    )?;
                }
            }
        } else if smooth_scroll_enabled {
            if let State::Test(ref test) = state {
                let prev_cell = scroller.current_col.round().max(0.0) as usize;
                if scroller.tick(Instant::now(), snap_threshold) {
                    if let Some(ref mut renderer) = kitty_renderer {
                        if let Some(vp) =
                            tape_viewport_for_mode(test.display_mode, terminal.size()?)
                        {
                            let (spans, _) = ui::build_tape_spans(
                                &test.words,
                                test.current_word,
                                &config.theme,
                            );
                            renderer.update_scroll(
                                &mut io::stdout(),
                                &spans,
                                vp,
                                scroller.current_col,
                            )?;
                        }
                    } else {
                        let next_cell = scroller.current_col.round().max(0.0) as usize;
                        if next_cell != prev_cell {
                            state.render_into(
                                &mut terminal,
                                &config,
                                make_tape_options(&scroller, false),
                            )?;
                        }
                    }
                }
            }
        }
    }

    if let Some(ref mut renderer) = kitty_renderer {
        let _ = renderer.clear(&mut io::stdout());
    }

    terminal::disable_raw_mode()?;
    execute!(
        io::stdout(),
        cursor::RestorePosition,
        cursor::Show,
        terminal::LeaveAlternateScreen,
    )?;

    if opt.debug {
        eprintln!("smooth_scroll: {smooth_scroll_debug}");
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn make_opt(path: PathBuf) -> Opt {
        Opt {
            contents: Some(path),
            debug: false,
            words: num::NonZeroUsize::new(50).unwrap(),
            config: None,
            language_file: None,
            language: None,
            list_languages: false,
            no_backtrack: false,
            sudden_death: false,
            no_backspace: false,
            tape: false,
            hybrid: false,
            no_smooth_scroll: false,
            command: None,
        }
    }

    #[test]
    fn gen_contents_empty_file_returns_empty_vec() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("empty.txt");
        fs::File::create(&path).unwrap();

        let contents = make_opt(path).gen_contents().unwrap();
        assert!(contents.is_empty(), "empty file should produce empty vec");
    }

    #[test]
    fn gen_contents_nonempty_file_returns_words() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("words.txt");
        let mut f = fs::File::create(&path).unwrap();
        writeln!(f, "hello world rust").unwrap();

        let contents = make_opt(path).gen_contents().unwrap();
        assert!(!contents.is_empty(), "non-empty file should produce words");
    }
}
