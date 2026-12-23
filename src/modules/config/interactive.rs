use super::{Page, button};
use crate::{
    plugins::Plugins,
    rich::escape,
    runtime::{GridGame, Pager, Runtime},
};
use grammers_client::message::Button;
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

const TTL: Duration = Duration::from_secs(15 * 60);
const MAX_ACTIVE: usize = 32;
const BEAR_NAME: &str = "🐻 Мишка";

fn is_fresh(created: Instant) -> bool {
    created.elapsed() < TTL
}

fn generate_token() -> Option<String> {
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes).ok()?;
    Some(format!("{:016x}", u64::from_le_bytes(bytes)))
}

fn random_bool() -> Option<bool> {
    let mut byte = [0u8; 1];
    getrandom::fill(&mut byte).ok()?;
    Some(byte[0] & 1 == 1)
}

fn text_page(text: impl Into<String>) -> Page {
    Page {
        text: text.into(),
        rows: Vec::new(),
    }
}

fn cell_emoji(cell: u8) -> &'static str {
    match cell {
        b'x' => "❌",
        b'o' => "⭕️",
        _ => " ",
    }
}

fn side_emoji(is_x: bool) -> &'static str {
    if is_x { "❌" } else { "⭕️" }
}

fn player_side(game: &GridGame, user_id: i64) -> Option<bool> {
    if game.ai {
        let human_id = game
            .opponent
            .as_ref()
            .map(|(id, _)| *id)
            .unwrap_or(game.owner_id);
        (user_id == human_id).then_some(game.owner_is_x)
    } else if user_id == game.owner_id {
        Some(game.owner_is_x)
    } else if game.opponent.as_ref().is_some_and(|(id, _)| *id == user_id) {
        Some(!game.owner_is_x)
    } else {
        None
    }
}

fn player_name(game: &GridGame, is_x: bool) -> &str {
    let raw = if game.ai {
        if is_x == game.owner_is_x {
            game.opponent
                .as_ref()
                .map(|(_, name)| name.as_str())
                .unwrap_or(&game.owner_name)
        } else {
            BEAR_NAME
        }
    } else if is_x == game.owner_is_x {
        &game.owner_name
    } else {
        game.opponent
            .as_ref()
            .map(|(_, name)| name.as_str())
            .unwrap_or("?")
    };
    if raw.trim().is_empty() { "Игрок" } else { raw }
}

fn parse_cell(action: &str) -> Option<usize> {
    let [byte] = action.as_bytes() else {
        return None;
    };
    if (b'0'..=b'8').contains(byte) {
        Some((byte - b'0') as usize)
    } else {
        None
    }
}

fn parse_step_output(output: &str) -> Option<([u8; 9], u8)> {
    let bytes = output.as_bytes();
    if bytes.len() != 10 {
        return None;
    }
    if !bytes[..9].iter().all(|b| matches!(b, b'.' | b'x' | b'o')) {
        return None;
    }
    let status = bytes[9];
    if !matches!(status, b'.' | b'=' | b'x' | b'o') {
        return None;
    }
    let mut board = [b'.'; 9];
    board.copy_from_slice(&bytes[..9]);
    Some((board, status))
}

fn step_plugin(
    plugins: &Plugins,
    plugin_id: &str,
    board: &[u8; 9],
    side: u8,
    move_byte: u8,
    options: &BTreeMap<String, String>,
) -> Result<([u8; 9], u8), &'static str> {
    let plugin = plugins
        .items
        .get(plugin_id)
        .filter(|p| p.info.game.as_deref() == Some("grid3"))
        .ok_or("Игровой модуль не загружен")?;
    let mut input = [0u8; 11];
    input[..9].copy_from_slice(board);
    input[9] = side;
    input[10] = move_byte;
    let args = std::str::from_utf8(&input).map_err(|_| "Ошибка игрового модуля")?;
    let response = plugin
        .call("__step", args, options)
        .map_err(|_| "Ошибка игрового модуля")?;
    parse_step_output(&response).ok_or("Ошибка игрового модуля")
}

fn render_ascii_board(board: &[u8; 9]) -> String {
    let ch = |b: u8| match b {
        b'x' => 'X',
        b'o' => 'O',
        _ => '.',
    };
    format!(
        "{} | {} | {}\n--+---+--\n{} | {} | {}\n--+---+--\n{} | {} | {}",
        ch(board[0]),
        ch(board[1]),
        ch(board[2]),
        ch(board[3]),
        ch(board[4]),
        ch(board[5]),
        ch(board[6]),
        ch(board[7]),
        ch(board[8]),
    )
}

fn win_page(game: &GridGame, board: &[u8; 9], winner: u8) -> Page {
    let winner_is_x = winner == b'x';
    let winner_name = escape(player_name(game, winner_is_x));
    let symbol = side_emoji(winner_is_x);
    let ascii = render_ascii_board(board);
    text_page(format!(
        "🧠 <b>Игра окончена!</b>\n🏆 Победитель: <b>{winner_name}</b> ({symbol})\n<pre>{ascii}</pre>"
    ))
}

fn draw_page() -> Page {
    text_page("🧠 <b>Игра окончена!</b>\n<i>🐉 Ничья!</i>")
}

pub(super) fn create_game(
    rt: &mut Runtime,
    plugin_id: String,
    ai: bool,
    owner_id: i64,
    owner_name: String,
) -> Option<String> {
    rt.games.retain(|_, g| is_fresh(g.created));
    if rt.games.len() >= MAX_ACTIVE {
        return None;
    }
    let token = generate_token()?;
    rt.games.insert(
        token.clone(),
        GridGame {
            created: Instant::now(),
            plugin_id,
            ai,
            owner_id,
            owner_name,
            opponent: None,
            board: [b'.'; 9],
            turn_x: true,
            owner_is_x: true,
            started: false,
        },
    );
    Some(token)
}

pub(super) fn game_page(rt: &Runtime, token: &str) -> Option<Page> {
    let game = rt.games.get(token).filter(|g| is_fresh(g.created))?;
    if !game.started {
        let (text, label) = if game.ai {
            (
                "🐻 <b>Мишка готов сражаться! А что насчет тебя?</b>",
                "🧠 Let's go!",
            )
        } else {
            (
                "🧠 <b>Поиграть захотелось? Поиграем!</b>\n<i>Ожидание второго игрока...</i>",
                "💪 Play",
            )
        };
        return Some(Page {
            text: text.into(),
            rows: vec![vec![Button::data(label, format!("game:{token}:join"))]],
        });
    }
    let x_name = escape(player_name(game, true));
    let o_name = escape(player_name(game, false));
    let turn_name = escape(player_name(game, game.turn_x));
    let turn_symbol = side_emoji(game.turn_x);
    let text = format!(
        "🧠 <b>Крестики-нолики</b>\n❌ {x_name} vs ⭕️ {o_name}\n\nХод: <b>{turn_name}</b> ({turn_symbol})"
    );
    let rows = (0..3)
        .map(|row| {
            (0..3)
                .map(|col| {
                    let idx = row * 3 + col;
                    Button::data(cell_emoji(game.board[idx]), format!("game:{token}:{idx}"))
                })
                .collect()
        })
        .collect();
    Some(Page { text, rows })
}

pub(super) fn handle_game_click(
    rt: &mut Runtime,
    token: &str,
    action: &str,
    clicker_id: i64,
    clicker_name: String,
    options: &BTreeMap<String, String>,
) -> Result<Page, &'static str> {
    rt.games.retain(|_, g| is_fresh(g.created));
    if !rt.games.contains_key(token) {
        return Err("Игра завершена или устарела");
    }
    if action == "join" {
        let (ai, plugin_id) = {
            let game = rt.games.get(token).ok_or("Игра завершена или устарела")?;
            if game.started {
                return Err("Игра уже идёт");
            }
            if !game.ai && clicker_id == game.owner_id {
                return Err("Ты не можешь играть сам с собой!");
            }
            (game.ai, game.plugin_id.clone())
        };
        let owner_is_x = random_bool().ok_or("Ошибка генератора случайных чисел")?;
        let opening = if ai && !owner_is_x {
            Some(step_plugin(
                &rt.plugins,
                &plugin_id,
                &[b'.'; 9],
                b'x',
                b'?',
                options,
            )?)
        } else {
            None
        };
        let game = rt
            .games
            .get_mut(token)
            .ok_or("Игра завершена или устарела")?;
        game.opponent = Some((clicker_id, clicker_name));
        game.owner_is_x = owner_is_x;
        game.started = true;
        game.turn_x = true;
        if let Some((board, status)) = opening {
            game.board = board;
            match status {
                b'x' | b'o' => {
                    let game = rt.games.remove(token).ok_or("Игра завершена или устарела")?;
                    return Ok(win_page(&game, &board, status));
                }
                b'=' => {
                    rt.games.remove(token);
                    return Ok(draw_page());
                }
                _ => game.turn_x = false,
            }
        }
        return game_page(rt, token).ok_or("Игра завершена или устарела");
    }

    let cell = parse_cell(action).ok_or("Неверное действие")?;
    let (plugin_id, ai, board, player_is_x) = {
        let game = rt.games.get(token).ok_or("Игра завершена или устарела")?;
        if !game.started {
            return Err("Игра ещё не началась");
        }
        let player_is_x = player_side(game, clicker_id).ok_or("Это не твоя игра, не мешай")?;
        if game.turn_x != player_is_x {
            return Err("Ожидание хода");
        }
        if game.board[cell] != b'.' {
            return Err("Эта клетка уже заполнена");
        }
        (game.plugin_id.clone(), game.ai, game.board, player_is_x)
    };

    let side = if player_is_x { b'x' } else { b'o' };
    let (board, status) = step_plugin(
        &rt.plugins,
        &plugin_id,
        &board,
        side,
        b'0' + cell as u8,
        options,
    )?;
    match status {
        b'x' | b'o' => {
            let game = rt.games.remove(token).ok_or("Игра завершена или устарела")?;
            return Ok(win_page(&game, &board, status));
        }
        b'=' => {
            rt.games.remove(token);
            return Ok(draw_page());
        }
        _ => {}
    }

    if ai {
        let ai_side = if player_is_x { b'o' } else { b'x' };
        let (ai_board, ai_status) =
            step_plugin(&rt.plugins, &plugin_id, &board, ai_side, b'?', options)?;
        match ai_status {
            b'x' | b'o' => {
                let game = rt.games.remove(token).ok_or("Игра завершена или устарела")?;
                return Ok(win_page(&game, &ai_board, ai_status));
            }
            b'=' => {
                rt.games.remove(token);
                return Ok(draw_page());
            }
            _ => {
                let game = rt
                    .games
                    .get_mut(token)
                    .ok_or("Игра завершена или устарела")?;
                game.board = ai_board;
                game.turn_x = player_is_x;
            }
        }
    } else {
        let game = rt
            .games
            .get_mut(token)
            .ok_or("Игра завершена или устарела")?;
        game.board = board;
        game.turn_x = !player_is_x;
    }

    game_page(rt, token).ok_or("Игра завершена или устарела")
}

pub(super) fn create_pager(
    rt: &mut Runtime,
    pages: Vec<String>,
    prev_label: String,
    next_label: String,
    close_label: String,
) -> Option<String> {
    if pages.is_empty() {
        return None;
    }
    rt.pagers.retain(|_, p| is_fresh(p.created));
    if rt.pagers.len() >= MAX_ACTIVE {
        return None;
    }
    let token = generate_token()?;
    rt.pagers.insert(
        token.clone(),
        Pager {
            created: Instant::now(),
            pages,
            prev_label,
            next_label,
            close_label,
        },
    );
    Some(token)
}

pub(super) fn pager_page(rt: &Runtime, token: &str, index: usize) -> Option<Page> {
    let pager = rt
        .pagers
        .get(token)
        .filter(|p| is_fresh(p.created) && !p.pages.is_empty())?;
    let safe_index = index.min(pager.pages.len() - 1);
    let mut rows = Vec::new();
    let mut nav = Vec::new();
    if safe_index > 0 {
        let label = if pager.prev_label.is_empty() {
            "◀️"
        } else {
            &pager.prev_label
        };
        nav.push(button(label, &format!("pager:{token}:{}", safe_index - 1)));
    }
    if safe_index + 1 < pager.pages.len() {
        let label = if pager.next_label.is_empty() {
            "▶️"
        } else {
            &pager.next_label
        };
        nav.push(button(label, &format!("pager:{token}:{}", safe_index + 1)));
    }
    if !nav.is_empty() {
        rows.push(nav);
    }
    if !pager.close_label.is_empty() {
        rows.push(vec![button(
            &pager.close_label,
            &format!("pager:{token}:close"),
        )]);
    }
    Some(Page {
        text: pager.pages[safe_index].clone(),
        rows,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use grammers_client::tl::enums::{InlineButtonType, KeyboardInlineButton};
    use std::{path::Path, process::Command, sync::OnceLock};

    fn btn_info(button: &Button) -> (String, String) {
        let KeyboardInlineButton::Button(raw) = &button.raw;
        let data = match &raw.r#type {
            InlineButtonType::Callback(cb) => String::from_utf8(cb.data.clone()).unwrap(),
            _ => panic!("expected callback button"),
        };
        (raw.text.clone(), data)
    }

    fn tictactoe_wasm() -> Option<&'static [u8]> {
        static BYTES: OnceLock<Option<Vec<u8>>> = OnceLock::new();
        BYTES
            .get_or_init(|| {
                let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
                let prebuilt = manifest_dir.join("plugins/tictactoe.wasm");
                if let Ok(bytes) = std::fs::read(&prebuilt) {
                    return Some(bytes);
                }
                let src = manifest_dir.join("plugins/tictactoe.rs");
                if !src.exists() {
                    return None;
                }
                let dir = tempfile::tempdir().ok()?;
                let out = dir.path().join("tictactoe.wasm");
                let status = Command::new("rustc")
                    .args([
                        "--edition",
                        "2024",
                        "--crate-type",
                        "cdylib",
                        "--target",
                        "wasm32-unknown-unknown",
                        "-C",
                        "opt-level=z",
                        "-C",
                        "strip=symbols",
                        "-C",
                        "panic=abort",
                    ])
                    .arg(&src)
                    .arg("-o")
                    .arg(&out)
                    .status()
                    .ok()?;
                if !status.success() {
                    return None;
                }
                std::fs::read(out).ok()
            })
            .as_deref()
    }

    fn runtime_with_tictactoe() -> Option<(Runtime, tempfile::TempDir, String)> {
        let wasm = tictactoe_wasm()?;
        let dir = tempfile::tempdir().ok()?;
        let mut rt = Runtime::default();
        rt.plugins = Plugins::open(dir.path()).ok()?;
        let id = rt.plugins.install(wasm, &BTreeMap::new()).ok()?;
        Some((rt, dir, id))
    }

    #[test]
    fn pager_navigation_clamping_expiry_and_limit() {
        let mut rt = Runtime::default();
        assert!(create_pager(&mut rt, vec![], "Prev".into(), "Next".into(), "Close".into()).is_none());

        let single = create_pager(
            &mut rt,
            vec!["<b>Only</b>".into()],
            "Prev".into(),
            "Next".into(),
            "Close".into(),
        )
        .unwrap();
        assert_eq!(single.len(), 16);
        assert!(single.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
        let only_page = pager_page(&rt, &single, 0).unwrap();
        assert_eq!(only_page.text, "<b>Only</b>");
        assert_eq!(only_page.rows.len(), 1);
        assert_eq!(
            btn_info(&only_page.rows[0][0]),
            ("Close".into(), format!("cfg:pager:{single}:close"))
        );

        let token = create_pager(
            &mut rt,
            vec!["P1".into(), "P2".into(), "P3".into()],
            "◀️".into(),
            "▶️".into(),
            "🔻".into(),
        )
        .unwrap();

        let p0 = pager_page(&rt, &token, 0).unwrap();
        assert_eq!(p0.text, "P1");
        assert_eq!(p0.rows.len(), 2);
        assert_eq!(p0.rows[0].len(), 1);
        assert_eq!(
            btn_info(&p0.rows[0][0]),
            ("▶️".into(), format!("cfg:pager:{token}:1"))
        );
        assert_eq!(
            btn_info(&p0.rows[1][0]),
            ("🔻".into(), format!("cfg:pager:{token}:close"))
        );

        let p1 = pager_page(&rt, &token, 1).unwrap();
        assert_eq!(p1.text, "P2");
        assert_eq!(p1.rows[0].len(), 2);
        assert_eq!(
            btn_info(&p1.rows[0][0]),
            ("◀️".into(), format!("cfg:pager:{token}:0"))
        );
        assert_eq!(
            btn_info(&p1.rows[0][1]),
            ("▶️".into(), format!("cfg:pager:{token}:2"))
        );

        let p_clamped = pager_page(&rt, &token, 99).unwrap();
        assert_eq!(p_clamped.text, "P3");
        assert_eq!(p_clamped.rows[0].len(), 1);
        assert_eq!(
            btn_info(&p_clamped.rows[0][0]),
            ("◀️".into(), format!("cfg:pager:{token}:1"))
        );

        assert!(pager_page(&rt, "nonexistent", 0).is_none());

        // Fill up to MAX_ACTIVE (already have 2).
        for i in 2..MAX_ACTIVE {
            assert!(
                create_pager(
                    &mut rt,
                    vec![format!("item {i}")],
                    "◀️".into(),
                    "▶️".into(),
                    "🔻".into(),
                )
                .is_some()
            );
        }
        assert!(
            create_pager(
                &mut rt,
                vec!["overflow".into()],
                "◀️".into(),
                "▶️".into(),
                "🔻".into(),
            )
            .is_none()
        );

        if let Some(expired) = Instant::now().checked_sub(TTL + Duration::from_secs(1)) {
            rt.pagers.get_mut(&token).unwrap().created = expired;
            assert!(pager_page(&rt, &token, 0).is_none());
            assert!(
                create_pager(
                    &mut rt,
                    vec!["fresh".into()],
                    "◀️".into(),
                    "▶️".into(),
                    "🔻".into(),
                )
                .is_some()
            );
            assert!(!rt.pagers.contains_key(&token));
        }
    }

    #[test]
    fn game_creation_prompts_limits_and_formatting() {
        let mut rt = Runtime::default();
        let pvp = create_game(&mut rt, "tictactoe".into(), false, 1, "Alice <1>".into()).unwrap();
        let ai = create_game(&mut rt, "tictactoe".into(), true, 1, "Alice".into()).unwrap();
        assert_eq!(pvp.len(), 16);
        assert!(pvp.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
        assert_eq!(rt.games[&pvp].board, [b'.'; 9]);

        let pvp_prompt = game_page(&rt, &pvp).unwrap();
        assert_eq!(
            pvp_prompt.text,
            "🧠 <b>Поиграть захотелось? Поиграем!</b>\n<i>Ожидание второго игрока...</i>"
        );
        assert_eq!(
            btn_info(&pvp_prompt.rows[0][0]),
            ("💪 Play".into(), format!("game:{pvp}:join"))
        );

        let ai_prompt = game_page(&rt, &ai).unwrap();
        assert_eq!(
            ai_prompt.text,
            "🐻 <b>Мишка готов сражаться! А что насчет тебя?</b>"
        );
        assert_eq!(
            btn_info(&ai_prompt.rows[0][0]),
            ("🧠 Let's go!".into(), format!("game:{ai}:join"))
        );

        // Verify started board rendering & HTML escaping.
        let g = rt.games.get_mut(&pvp).unwrap();
        g.started = true;
        g.opponent = Some((2, "Bob & <Co>".into()));
        g.owner_is_x = true;
        g.turn_x = false;
        g.board = *b"x...o....";
        let board_page = game_page(&rt, &pvp).unwrap();
        assert!(board_page.text.contains("Alice &lt;1&gt;"));
        assert!(board_page.text.contains("Bob &amp; &lt;Co&gt;"));
        assert!(board_page.text.contains("Ход: <b>Bob &amp; &lt;Co&gt;</b> (⭕️)"));
        assert_eq!(board_page.rows.len(), 3);
        assert_eq!(board_page.rows[0].len(), 3);
        assert_eq!(
            btn_info(&board_page.rows[0][0]),
            ("❌".into(), format!("game:{pvp}:0"))
        );
        assert_eq!(
            btn_info(&board_page.rows[0][1]),
            (" ".into(), format!("game:{pvp}:1"))
        );
        assert_eq!(
            btn_info(&board_page.rows[1][1]),
            ("⭕️".into(), format!("game:{pvp}:4"))
        );
        assert_eq!(
            btn_info(&board_page.rows[2][2]),
            (" ".into(), format!("game:{pvp}:8"))
        );

        assert_eq!(
            render_ascii_board(b"x.o.x..o."),
            "X | . | O\n--+---+--\n. | X | .\n--+---+--\n. | O | ."
        );
        assert_eq!(parse_cell("0"), Some(0));
        assert_eq!(parse_cell("8"), Some(8));
        assert_eq!(parse_cell("9"), None);
        assert_eq!(parse_cell("join"), None);
        assert_eq!(parse_step_output("x...o....."), Some((*b"x...o....", b'.')));
        assert_eq!(parse_step_output("invalid"), None);
        assert_eq!(parse_step_output("x...o....!"), None);

        // Fill up to MAX_ACTIVE (already have 2).
        for i in 2..MAX_ACTIVE {
            assert!(create_game(&mut rt, "tictactoe".into(), false, i as i64, "U".into()).is_some());
        }
        assert!(create_game(&mut rt, "tictactoe".into(), false, 999, "Overflow".into()).is_none());

        if let Some(expired) = Instant::now().checked_sub(TTL + Duration::from_secs(1)) {
            rt.games.get_mut(&ai).unwrap().created = expired;
            assert!(game_page(&rt, &ai).is_none());
            assert_eq!(
                handle_game_click(&mut rt, &ai, "join", 1, "Alice".into(), &BTreeMap::new())
                    .err(),
                Some("Игра завершена или устарела")
            );
            assert!(create_game(&mut rt, "tictactoe".into(), true, 999, "Fresh".into()).is_some());
        }
    }

    #[test]
    fn game_click_validation_errors() {
        let mut rt = Runtime::default();
        let opts = BTreeMap::new();
        assert_eq!(
            handle_game_click(&mut rt, "missing", "join", 1, "Alice".into(), &opts).err(),
            Some("Игра завершена или устарела")
        );

        let token = create_game(&mut rt, "tictactoe".into(), false, 10, "Alice".into()).unwrap();
        assert_eq!(
            handle_game_click(&mut rt, &token, "0", 10, "Alice".into(), &opts).err(),
            Some("Игра ещё не началась")
        );
        assert_eq!(
            handle_game_click(&mut rt, &token, "join", 10, "Alice".into(), &opts).err(),
            Some("Ты не можешь играть сам с собой!")
        );

        let started =
            handle_game_click(&mut rt, &token, "join", 20, "Bob".into(), &opts).unwrap();
        assert_eq!(started.rows.len(), 3);
        assert_eq!(
            handle_game_click(&mut rt, &token, "join", 30, "Carol".into(), &opts).err(),
            Some("Игра уже идёт")
        );
        assert_eq!(
            handle_game_click(&mut rt, &token, "0", 30, "Carol".into(), &opts).err(),
            Some("Это не твоя игра, не мешай")
        );

        let (x_id, o_id) = if rt.games[&token].owner_is_x {
            (10, 20)
        } else {
            (20, 10)
        };
        assert_eq!(
            handle_game_click(&mut rt, &token, "0", o_id, "O".into(), &opts).err(),
            Some("Ожидание хода")
        );
        rt.games.get_mut(&token).unwrap().board[0] = b'x';
        assert_eq!(
            handle_game_click(&mut rt, &token, "0", x_id, "X".into(), &opts).err(),
            Some("Эта клетка уже заполнена")
        );
        assert_eq!(
            handle_game_click(&mut rt, &token, "bad", x_id, "X".into(), &opts).err(),
            Some("Неверное действие")
        );
    }

    #[test]
    fn pvp_win_and_draw_with_tictactoe_wasm() {
        let Some((mut rt, _dir, plugin_id)) = runtime_with_tictactoe() else {
            return;
        };
        let opts = BTreeMap::new();

        // 1. PvP win scenario: X wins across top row (0, 1, 2).
        let token = create_game(&mut rt, plugin_id.clone(), false, 1, "Alice <X>".into()).unwrap();
        handle_game_click(&mut rt, &token, "join", 2, "Bob".into(), &opts).unwrap();
        let (x_id, x_name, o_id, o_name) = if rt.games[&token].owner_is_x {
            (1, "Alice &lt;X&gt;", 2, "Bob")
        } else {
            (2, "Bob", 1, "Alice &lt;X&gt;")
        };

        let p = handle_game_click(&mut rt, &token, "0", x_id, "X".into(), &opts).unwrap();
        assert_eq!(btn_info(&p.rows[0][0]).0, "❌");
        assert!(p.text.contains(o_name));

        let p = handle_game_click(&mut rt, &token, "3", o_id, "O".into(), &opts).unwrap();
        assert_eq!(btn_info(&p.rows[1][0]).0, "⭕️");

        handle_game_click(&mut rt, &token, "1", x_id, "X".into(), &opts).unwrap();
        handle_game_click(&mut rt, &token, "4", o_id, "O".into(), &opts).unwrap();
        let win = handle_game_click(&mut rt, &token, "2", x_id, "X".into(), &opts).unwrap();
        assert!(win.rows.is_empty());
        assert!(win.text.contains(x_name));
        assert!(win.text.contains("❌"));
        assert!(win.text.contains("<pre>X | X | X\n--+---+--\nO | O | .\n--+---+--\n. | . | .</pre>"));
        assert!(!rt.games.contains_key(&token));
        assert_eq!(
            handle_game_click(&mut rt, &token, "5", o_id, "O".into(), &opts).err(),
            Some("Игра завершена или устарела")
        );

        // 2. PvP draw scenario: 0,4,2,1,7,3,5,8,6.
        let token = create_game(&mut rt, plugin_id, false, 1, "Alice".into()).unwrap();
        handle_game_click(&mut rt, &token, "join", 2, "Bob".into(), &opts).unwrap();
        let (x_id, o_id) = if rt.games[&token].owner_is_x {
            (1, 2)
        } else {
            (2, 1)
        };
        let moves = [
            (x_id, "0"),
            (o_id, "4"),
            (x_id, "2"),
            (o_id, "1"),
            (x_id, "7"),
            (o_id, "3"),
            (x_id, "5"),
            (o_id, "8"),
        ];
        for (uid, cell) in moves {
            let page = handle_game_click(&mut rt, &token, cell, uid, "P".into(), &opts).unwrap();
            assert_eq!(page.rows.len(), 3);
        }
        let draw = handle_game_click(&mut rt, &token, "6", x_id, "P".into(), &opts).unwrap();
        assert!(draw.rows.is_empty());
        assert_eq!(draw.text, "🧠 <b>Игра окончена!</b>\n<i>🐉 Ничья!</i>");
        assert!(!rt.games.contains_key(&token));
    }

    #[test]
    fn ai_game_flow_with_tictactoe_wasm() {
        let Some((mut rt, _dir, plugin_id)) = runtime_with_tictactoe() else {
            return;
        };
        let opts = BTreeMap::new();

        // Owner can join their own AI game.
        let token = create_game(&mut rt, plugin_id.clone(), true, 42, "Player".into()).unwrap();
        let first = handle_game_click(&mut rt, &token, "join", 42, "Player".into(), &opts).unwrap();
        assert_eq!(first.rows.len(), 3);
        let human_is_x = rt.games[&token].owner_is_x;
        if human_is_x {
            assert_eq!(rt.games[&token].board, [b'.'; 9]);
            assert!(rt.games[&token].turn_x);
        } else {
            assert_eq!(rt.games[&token].board[4], b'x');
            assert!(!rt.games[&token].turn_x);
        }

        // Another user cannot interfere in this AI game.
        assert_eq!(
            handle_game_click(&mut rt, &token, "0", 99, "Intruder".into(), &opts).err(),
            Some("Это не твоя игра, не мешай")
        );

        // Play until completion (minimax Bear wins or draws).
        let mut finished = None;
        for _ in 0..9 {
            let Some(game) = rt.games.get(&token) else {
                break;
            };
            let cell = game.board.iter().position(|&b| b == b'.').unwrap();
            let page = handle_game_click(
                &mut rt,
                &token,
                &cell.to_string(),
                42,
                "Player".into(),
                &opts,
            )
            .unwrap();
            if page.rows.is_empty() {
                finished = Some(page);
                break;
            }
        }
        let end = finished.expect("AI game must reach terminal state");
        assert!(!rt.games.contains_key(&token));
        assert!(end.text.contains("Ничья") || end.text.contains(BEAR_NAME));

        // Non-owner joining an AI game becomes the sole human player.
        let token2 = create_game(&mut rt, plugin_id, true, 1, "Owner".into()).unwrap();
        handle_game_click(&mut rt, &token2, "join", 77, "Guest".into(), &opts).unwrap();
        assert_eq!(
            handle_game_click(&mut rt, &token2, "0", 1, "Owner".into(), &opts).err(),
            Some("Это не твоя игра, не мешай")
        );
        let free = rt.games[&token2]
            .board
            .iter()
            .position(|&b| b == b'.')
            .unwrap();
        assert!(
            handle_game_click(
                &mut rt,
                &token2,
                &free.to_string(),
                77,
                "Guest".into(),
                &opts,
            )
            .is_ok()
        );
    }
}
