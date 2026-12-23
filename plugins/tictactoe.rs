// Rust port of TicTacToe 2.0.0 by hikariatama, AGPL-3.0.
// Host supplies a nine-cell board followed by the side to move and a cell or '?'.
#[path = "../sdk/ratko.rs"]
mod ratko;

const MANIFEST:&str=r#"{"name":"TicTacToe","game":"grid3","commands":{"tictactoe":"Начать новую игру в крестики-нолики","tictacai":"Сыграть с 🐻 Мишкой"}} "#;
const LINES:[u16;8]=[7,56,448,73,146,292,273,84];
fn won(side:u16)->bool {LINES.iter().any(|&line|side&line==line)}
fn search(us:u16,them:u16,mut alpha:i8,beta:i8)->(i8,u8){
    let count=(us|them).count_ones() as i8;
    if won(them){return (count-10,9)}
    if count==9{return (0,9)}
    let mut best=(-11,9);
    for cell in [4,0,2,6,8,1,3,5,7]{
        let bit=1u16<<cell;
        if (us|them)&bit!=0{continue}
        let score= -search(them,us|bit,-beta,-alpha).0;
        if score>best.0{best=(score,cell)}
        alpha=alpha.max(score);
        if alpha>=beta{break}
    }
    best
}
fn run(cmd:&str,args:&str,_:&std::collections::BTreeMap<&str,&str>)->String{
    match cmd{
        "tictactoe"=>return "🧠 Поиграть захотелось? Поиграем!\nОжидание второго игрока...".into(),
        "tictacai"=>return "🐻 Мишка готов сражаться! А что насчёт тебя?".into(),
        "__step"=>{},
        _=>return "invalid".into()
    }
    let mut bytes=args.as_bytes().to_vec();
    if bytes.len()!=11||!matches!(bytes[9],b'x'|b'o'){return "invalid".into()}
    let (mut us,mut them)=(0u16,0u16);
    for i in 0..9{
        if bytes[i]==bytes[9]{us|=1<<i}
        else if matches!(bytes[i],b'x'|b'o'){them|=1<<i}
        else if bytes[i]!=b'.'{return "invalid".into()}
    }
    if won(us)||won(them){return "invalid".into()}
    let cell=match bytes[10]{
        b'?' if us|them==0=>4,
        b'?'=>search(us,them,-11,11).1,
        b'0'..=b'8'=>bytes[10]-b'0',
        _=>9,
    };
    if cell>8||bytes[cell as usize]!=b'.'{return "invalid".into()}
    bytes[cell as usize]=bytes[9];
    bytes[9]=if won(us|(1<<cell)){bytes[9]}else if bytes[..9].contains(&b'.'){b'.'}else{b'='};
    bytes.truncate(10);
    String::from_utf8(bytes).unwrap()
}
