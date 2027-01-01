//! The words that sign-in mail uses. All in the folded form of [`Line`]: lowercase, no accents,
//! no apostrophes. A list for `has` is matched in the whole folded line, so a leading space means
//! "at the start of a word".

use super::lines::{Line, floor};

/// Names of a sign-in code on their own.
const SURE: &[&str] = &["otp", "passcode", "totp"];

/// The same in writing without spaces, or as one word.
#[rustfmt::skip]
const SURE_PARTS: &[&str] = &[
    "验证码", "驗證碼", "认证码", "校验码", "动态码", "動態碼", "安全码", "安全碼", "确认码", "登录码", "認証コード", "確認コード",
    "認証番号", "検証コード", "ワンタイム", "ログインコード", "セキュリティコード", "인증번호", "인증 번호", "인증코드", "인증 코드", "확인 코드",
    "확인코드", "보안 코드", "보안코드", "รหัสยืนยัน", "รหัส otp", "รหัสผ่านครั้งเดียว", "सत्यापन कोड",
];

#[rustfmt::skip]
const ENGLISH_CODE: &[&str] = &[
    "code", "codes", "passcodes", "password", "passphrase", "pin", "token",
];

/// What an English code is for. Before the code word: "verification code". Not "authorization":
/// card receipts carry an authorization code.
#[rustfmt::skip]
const ENGLISH_KIND: &[&str] = &[
    "verification", "verify", "security", "login", "logon", "signin", "signup", "onetime",
    "confirmation", "access", "temporary", "activation", "registration", "2fa", "mfa", "otp",
    "auth", "authentication", "authenticator", "validation", "email", "magic", "unique",
];
#[rustfmt::skip]
const ENGLISH_KIND_PAIR: &[(&str, &str)] = &[
    ("sign", "in"), ("log", "in"), ("log", "on"), ("sign", "up"), ("one", "time"),
    ("single", "use"), ("two", "step"), ("two", "factor"), ("2", "step"), ("2", "factor"),
];

/// "Code" in other languages.
#[rustfmt::skip]
const CODE: &[&str] = &[
    "code", "codigo", "codice", "codul", "cod", "kod", "kode", "koda", "kodu", "kodun", "kodunuz",
    "kodunu", "koden", "kodas", "kods", "koodi", "kodem", "contrasena", "senha", "clave", "pin",
    "passwort", "kennwort", "haslo", "sifre", "sifreniz", "код", "кода", "коду", "кодом",
    "пароль", "رمز", "الرمز", "رمزك", "كود", "الكود", "كلمه", "كلمة", "کد", "קוד", "הקוד",
    "κωδικος", "κωδικο", "ma", "wachtwoord",
];

/// What it is for, as the start of a word, before or after the code word.
#[rustfmt::skip]
const KIND: &[&str] = &[
    "verific", "seguridad", "seguranca", "securit", "sicurezza", "acces", "dacces",
    "acess", "confirma", "conferma", "autentic", "authentif", "connexion", "validat",
    "validac", "unic", "usage", "monouso", "activa", "ativacao", "attivazione", "inicio",
    "ingreso", "login", "weryfik", "bezpiecz", "jednoraz", "potwierdz", "logowan", "aktywac",
    "dogrulama", "guvenlik", "onay", "giris", "tek", "aktivasyon", "verifik", "overovac",
    "overeni", "potvrz", "potvrd", "bekreft", "bekraft", "engang", "sakerhets", "sikkerhets",
    "keamanan", "masuk", "vahvistus", "megerosit", "ellenorz", "xac", "bao", "otp", "подтвержд",
    "безопасн", "доступа", "проверк", "провероч", "одноразов", "вход", "подтверд", "авториз",
    "підтвердж", "безпек", "التحقق", "تحقق", "التاكيد", "تاكيد", "الامان", "امان", "الدخول",
    "دخول", "التفعيل", "تفعيل", "المرور", "تایید", "אימות", "אבטחה", "כניסה", "επαληθευσης",
    "ασφαλειας", "επιβεβαιωσης",
];

/// Germanic and Nordic compounds: "Bestätigungscode", "verificatiecode", "engångskod".
#[rustfmt::skip]
const COMPOUND_START: &[&str] = &[
    "bestatig", "sicherheit", "verifi", "anmelde", "einmal", "zugang", "zugriff", "login", "logg",
    "aktivier", "freischalt", "authenti", "beveilig", "bevestig", "toegang", "inlog", "eenmalig",
    "engang", "sakerhet", "sikkerhed", "sikkerhet", "bekraft", "bekreft", "godkend", "kontroll",
    "vahvistus", "turva", "kertakaytto", "access", "security", "registrier",
];
#[rustfmt::skip]
const COMPOUND_END: &[&str] = &[
    "code", "codes", "kod", "koden", "kode", "koder", "koodi", "koodisi", "passwort", "kennwort",
    "pin", "wachtwoord",
];

/// Words before "code" that make it another kind of code: "discount code", "código postal" has its
/// word after it.
#[rustfmt::skip]
const OTHER_BEFORE: &[&str] = &[
    "promo", "promotion", "promotional", "discount", "coupon", "voucher", "gift", "referral",
    "referrer", "refer", "invite", "invitation", "qr", "zip", "postal", "post", "area", "country",
    "source", "error", "status", "dress", "backup", "recovery", "booking", "reservation",
    "tracking", "swift", "sort", "tax", "product", "digital", "winning", "offer", "vs", "claude",
    "vibe", "exit", "bar", "github", "license", "licence", "sku", "student", "hs", "open",
    "airline", "tour", "event", "meeting", "webinar", "clean", "your source",
];
#[rustfmt::skip]
const OTHER_AFTER: &[&str] = &[
    "review", "reviews", "reviewer", "base", "space", "snippet", "snippets", "postal", "promo",
    "promocional", "promozionale", "sconto", "descuento", "desconto", "rabatowy", "pocztowy",
    "iban",
];
/// Later in the sentence: "use code X at checkout".
const OTHER_LATER: &[&str] = &["checkout", "discount", "off", "save", "bundle", "order"];

/// Only sign-in mail says this, in the languages of the lists above.
#[rustfmt::skip]
const WARNING: &[&str] = &[
    " not request", " didnt request", " havent request", " not ask for", " didnt ask for",
    " not attempt", " didnt attempt", " not try", " didnt try", " not initiate",
    " didnt initiate", " not make this", " didnt make this", " not you", " wasnt you",
    " isnt you", " not share", " dont share", " never share", " not sharing", " not forward",
    " used once", " use once", " only once", " ignore this", " ignore the", " ignore it",
    " disregard this", " safely ignore", " not expecting", " werent expecting",
    " arent expecting", " wasnt expecting", " never ask",
    // Spanish, Portuguese, French, Italian
    " no solicit", " no lo compart", " no compart", " nao solicit", " nao compart", " ignora",
    " ignore ", " ignorer", " navez pas", " netes pas", " ne partag", " ne communiqu",
    " ne le partag", " non hai richiesto", " non condivid", " non hai effettuato",
    // German, Dutch, Nordic
    " nicht angefordert", " nicht weiter", " ignorieren", " niemals weiter", " nicht mit",
    " niet aangevraagd", " negeren", " deel deze", " ignorera", " ignorere", " dela inte",
    " del ikke",
    // Polish, Czech, Turkish, Vietnamese, Indonesian
    " zignoruj", " nie udostepni", " ignorujte", " nesdilejte", " paylasma", " dikkate alma",
    " gormezden", " khong chia se", " bo qua", " abaikan", " jangan ",
    // Russian, Ukrainian, Arabic, Hebrew, Greek
    "игнорируйте", " не сообщайте", " не передавайте", " никому", " не запрашивали", "ігноруйте",
    " не повідомляйте", " تتجاهل", "تجاهل", " لا تشارك", " عدم مشارك", " لم تطلب", " להתעלם",
    " התעלם", " αγνοησ",
    // Chinese, Japanese, Korean, Thai
    "忽略", "请勿", "請勿", "不要", "勿将", "泄露", "洩漏", "非本人", "無視", "心当たり", "共有しない", "무시", "공유하지", "본인이",
    "ละเว้น",
];

/// A time limit is one too: one of these with a duration in the same line.
#[rustfmt::skip]
const EXPIRES: &[&str] = &[
    " expir", " valid", " good for", " active for", " caduc", " vence", " vigencia", " scad",
    " gultig", " ablauf", " lauft", " geldig", " verloopt", " giltig", " gyldig", " wazn",
    " wygas", " plati", " gecerli", " sure", " hieu luc", " het han", " berlaku", " kedaluwarsa",
    " kadaluarsa", "действ", " истек", " дійсн", " صالح", " صلاحي", " تنتهي", " ينتهي", " תקף",
    " בתוקף", " ισχυει", "有效", "過期", "过期", "有効", "유효", "만료",
];
#[rustfmt::skip]
const DURATION: &[&str] = &[
    " min", " hour", " hr", " second", " heure", " hora", " ore ", " stund", " uur", " timm",
    " time ", " timer ", " godzin", " hodin", " dakika", " saat", " phut", " gio ", " menit",
    " jam ", "минут", "час", "хвилин", "годин", "دقيق", "دقائق", "ساع", "דקות", "λεπτα", "分",
    "小时", "小時", "時間", "분", "시간",
];

/// Mail about signing in.
#[rustfmt::skip]
pub const SIGN_IN: &[&str] = &[
    " sign in", " signing in", " signin", " log in", " logging in", " login", " sign up",
    " signing up", " verify", " verification", " verifying", " authentic", " new device",
    " new computer", " confirm your", " confirm it", " confirm that", " verific", " iniciar",
    " inicio de ses", " acced", " acess", " entrar", " fazer login", " connexion", " connecter",
    " identifi", " anmeld", " einlogg", " bestatig", " inlog", " aanmeld", " logga in", " logge",
    " zalogowa", " logowani", " weryfik", " prihlas", " giris", " dogrula", " dang nhap", " xac ",
    " masuk", " verifikasi", " вход", " войти", " войдите", " подтверд", " авториз", " увійти",
    " вхід", " підтверд", " تسجيل", " الدخول", " التحقق", " تاكيد", " להתחבר", " התחברות",
    " אימות", " συνδεσ", "登录", "登入", "登錄", "验证", "驗證", "注册", "ログイン", "認証", "確認", "로그인", "인증",
    "เข้าสู่ระบบ", "ยืนยัน",
];

/// Mail that sells something.
#[rustfmt::skip]
pub const OFFER: &[&str] = &[
    " % off", " % discount", " checkout", " coupon", " discount", " promo ", " voucher",
    " shop now", " gift", " free shipping", " bonus ", " sale ", " t cs ", " trading activity",
    " shop ",
];

/// A passcode in one of these opens a meeting or a file, not an account.
#[rustfmt::skip]
pub const OTHER_LOCK: &[&str] = &[
    " meeting id", " webinar", " zoom meeting", " dial in", " join the meeting",
    " join a meeting", " join meeting", " join zoom", " join the zoom", " join the webinar",
    " one tap mobile", " open the attach", " attached statement", " password protected",
    " date of birth",
];

/// Words that end the text right before a code: "your code is".
#[rustfmt::skip]
const IS: &[&str] = &[
    "is", "es", "e", "est", "ist", "lautet", "to", "jest", "ar", "er", "on", "je", "la", "هو",
    "هي", "είναι", "ειναι",
];
/// The first words after a code: "123456 is your code".
#[rustfmt::skip]
const IS_YOUR: &[&str] = &[
    "your", "the", "tu", "su", "o", "seu", "sua", "el", "votre", "le", "ton", "il", "tuo", "ihr",
    "dein", "der", "je", "uw", "din", "twoj", "ваш", "это",
];

#[rustfmt::skip]
const UNIT: &[&str] = &[
    "min", "mins", "minute", "minutes", "hour", "hours", "day", "days", "second", "seconds",
    "usd", "eur", "gbp", "egp", "aed", "sar", "inr", "gb", "mb", "kb", "am", "pm", "st", "street",
    "ave", "avenue", "road", "minuten", "minutos", "people", "users", "points", "items",
];
#[rustfmt::skip]
const OTHER_NUMBER: &[&str] = &[
    "order", "invoice", "ref", "reference", "ticket", "case", "account", "customer", "phone",
    "tel", "box", "ending", "suite", "floor", "id", "usd", "eur", "gbp", "egp", "aed",
    "copyright", "request", "since", "room", "ste", "fax", "call", "sms", "ip", "version",
    "build", "pedido", "factura",
];
const NUMBER_WORD: &[&str] = &["no", "number", "id", "in", "with", "nr"];

/// Any of the pieces in a folded line.
pub fn has(folded: &str, list: &[&str]) -> bool {
    list.iter().any(|word| folded.contains(word))
}

/// The line warns the reader, or gives a time limit.
pub fn warns(line: &Line) -> bool {
    has(&line.folded, WARNING) || (has(&line.folded, EXPIRES) && has(&line.folded, DURATION))
}

fn starts(word: &str, list: &[&str]) -> bool {
    list.iter().any(|start| word.starts_with(start))
}

fn compound(word: &str) -> bool {
    starts(word, COMPOUND_START) && COMPOUND_END.iter().any(|end| word.ends_with(end))
}

/// Writing without spaces: only these words can hold one of [`SURE_PARTS`].
fn sure_part(words: &[&str]) -> bool {
    words.iter().any(|word| !word.is_ascii()) && has(&words.join(" "), SURE_PARTS)
}

/// A word for a code of any kind.
pub fn has_code_word(words: &[&str]) -> bool {
    words.iter().any(|word| is_code_word(word)) || sure_part(words)
}

fn is_code_word(word: &str) -> bool {
    ENGLISH_CODE.contains(&word) || CODE.contains(&word) || SURE.contains(&word) || compound(word)
}

/// "verification code", "one-time password", "código de verificación".
pub fn names_sign_in_code(words: &[&str]) -> bool {
    (0..words.len()).any(|n| sign_in_code_at(words, n)) || sure_part(words)
}

fn sign_in_code_at(words: &[&str], n: usize) -> bool {
    let word = words[n];
    if SURE.contains(&word) || compound(word) {
        return true;
    }
    let before = &words[n.saturating_sub(3)..n];
    let after = &words[n + 1..words.len().min(n + 4)];
    let english = ENGLISH_CODE.contains(&word)
        && (before.iter().any(|w| ENGLISH_KIND.contains(w))
            || before
                .windows(2)
                .any(|pair| ENGLISH_KIND_PAIR.contains(&(pair[0], pair[1]))));
    english
        || (CODE.contains(&word)
            && (after.iter().any(|w| starts(w, KIND))
                || (word != "code" && word != "pin" && before.iter().any(|w| starts(w, KIND)))))
}

/// "discount code", "code review", "use code X at checkout".
pub fn names_other_code(words: &[&str]) -> bool {
    words.iter().enumerate().any(|(n, word)| {
        let code = ENGLISH_CODE.contains(word) || CODE.contains(word);
        code && *word != "password"
            && (n
                .checked_sub(1)
                .is_some_and(|i| OTHER_BEFORE.contains(&words[i]))
                || words
                    .get(n + 1)
                    .is_some_and(|next| OTHER_AFTER.contains(next))
                || words[n + 1..words.len().min(n + 7)]
                    .iter()
                    .any(|later| OTHER_LATER.contains(later)))
    })
}

/// `text` ends right before a candidate, and says that it is the code: "Your code is:".
pub fn before_code(text: &str) -> bool {
    let clause = text
        .rsplit(['!', '?', '。'])
        .next()
        .and_then(|text| text.rsplit(". ").next())
        .unwrap_or_default()
        .trim_end_matches(|c: char| c.is_whitespace() || "\"'“”‘*([「【".contains(c));
    let line = Line::new(clause);
    let words = line.words();
    if !has_code_word(&words) {
        return false;
    }
    clause.ends_with([':', '：', '-', '–', '—', '=', '是', '为', '為', 'は'])
        || words.last().is_some_and(|word| IS.contains(word))
}

/// `text` starts right after a candidate, and says that it is the code: "is your sign-in code".
pub fn after_code(text: &str) -> bool {
    let clause = text
        .split(['!', '?', '。'])
        .next()
        .and_then(|text| text.split(". ").next())
        .unwrap_or_default();
    let line = Line::new(clause);
    let words = line.words();
    match words[..] {
        ["as", ..] => has_code_word(&words),
        [is, your, ..] if IS.contains(&is) => {
            names_sign_in_code(&words) || (IS_YOUR.contains(&your) && has_code_word(&words))
        }
        _ => clause.trim_start().starts_with(['は', '是', '为', '為']) && has_code_word(&words),
    }
}

/// `text` starts right after a number that counts something: "minutes", "USD".
pub fn measures(text: &str) -> bool {
    let next = text.trim_start();
    let end = next
        .find(|c: char| !c.is_alphanumeric())
        .unwrap_or(next.len());
    UNIT.contains(&next[..end].to_lowercase().as_str())
}

/// `text` ends right before a number that names something else: "order no.", "©".
pub fn other_number(text: &str) -> bool {
    if text.trim_end().ends_with('©') {
        return true;
    }
    let last = floor(text, text.len().saturating_sub(40));
    let line = Line::new(&text[last..]);
    let mut words = line.words();
    if words.len() > 1 && words.last().is_some_and(|word| NUMBER_WORD.contains(word)) {
        words.pop();
    }
    words.last().is_some_and(|word| OTHER_NUMBER.contains(word))
}
