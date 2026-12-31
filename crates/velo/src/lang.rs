//! The languages of the interface.
//!
//! All words are in one table with a column per language, so a missing
//! translation does not compile. To add a language: a variant of [`Lang`], and
//! a column in both tables.

use std::fmt::Display;
use std::sync::atomic::{AtomicU8, Ordering};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lang {
    Uz,
    Ru,
    En,
}

impl Lang {
    pub const ALL: [Lang; 3] = [Lang::Uz, Lang::Ru, Lang::En];

    pub fn key(self) -> &'static str {
        match self {
            Lang::Uz => "uz",
            Lang::Ru => "ru",
            Lang::En => "en",
        }
    }

    /// Its name in the language itself, so everyone finds their own.
    pub fn name(self) -> &'static str {
        match self {
            Lang::Uz => "O\u{2018}zbekcha",
            Lang::Ru => "Русский",
            Lang::En => "English",
        }
    }

    /// The language a locale such as `ru_RU.UTF-8` asks for.
    fn of_locale(locale: &str) -> Lang {
        let code = locale.split(['_', '.', '@', '-']).next().unwrap_or("");
        Self::ALL.into_iter().find(|l| l.key().eq_ignore_ascii_case(code)).unwrap_or(Lang::En)
    }

    fn of_system() -> Lang {
        Self::of_locale(&crate::desktop::locale())
    }
}

static CURRENT: AtomicU8 = AtomicU8::new(Lang::Uz as u8);

/// Switches the interface; `None` follows the system.
pub fn set(choice: Option<Lang>) {
    CURRENT.store(choice.unwrap_or_else(Lang::of_system) as u8, Ordering::Relaxed);
}

fn current() -> Lang {
    Lang::ALL[CURRENT.load(Ordering::Relaxed) as usize]
}

/// The words of the current language.
pub fn t() -> &'static Text {
    words(current())
}

fn words(l: Lang) -> &'static Text {
    match l {
        Lang::Uz => &UZ,
        Lang::Ru => &RU,
        Lang::En => &EN,
    }
}

/// Puts `args` in place of the `{}`s of a translated sentence.
pub fn fill(sentence: &str, args: &[&dyn Display]) -> String {
    let mut parts = sentence.split("{}");
    let mut out = parts.next().unwrap_or("").to_string();
    for (i, part) in parts.enumerate() {
        if let Some(a) = args.get(i) {
            out.push_str(&a.to_string());
        }
        out.push_str(part);
    }
    out
}

macro_rules! texts {
    ($($name:ident: $uz:literal, $ru:literal, $en:literal;)*) => {
        pub struct Text { $(pub $name: &'static str,)* }
        static UZ: Text = Text { $($name: $uz,)* };
        static RU: Text = Text { $($name: $ru,)* };
        static EN: Text = Text { $($name: $en,)* };
        #[cfg(test)]
        const ROWS: &[(&str, [&str; 3])] = &[$((stringify!($name), [$uz, $ru, $en]),)*];
    };
}

texts! {
    // Messages.
    error: "Xato: {}", "Ошибка: {}", "Error: {}";
    cannot_open: "{} ochilmadi: {}", "Не удалось открыть {}: {}", "Cannot open {}: {}";
    damaged: "fayl buzilgan yoki to‘liq yuklanmagan", "файл повреждён или загружен не полностью", "the file is damaged or incomplete";
    no_video: "bu faylda video yo‘q", "в файле нет видео", "there is no video in this file";
    not_there: "bu manzilda hech narsa yo‘q", "по этому адресу ничего нет", "there is nothing at this address";
    not_let_in: "server ruxsat bermadi", "сервер не даёт доступа", "the server does not allow it";
    no_connection: "ulanib bo‘lmadi ({})", "нет соединения ({})", "no connection ({})";
    protected: "video himoyalangan (DRM)", "видео защищено (DRM)", "the video is protected (DRM)";
    live: "jonli", "эфир", "live";
    connection_lost: "Aloqa uzildi. Davom ettirish: Space", "Связь прервалась. Продолжить: пробел", "Connection lost. Space goes on";
    no_seeking: "Bu efirda oldinga-orqaga o‘tib bo‘lmaydi", "Этот поток нельзя перематывать", "This stream cannot be skipped through";
    no_address: "Buferda video manzili yo‘q", "В буфере нет адреса видео", "There is no address of a video on the clipboard";
    opening: "{} ochilmoqda…", "Открываем {}…", "Opening {}…";
    no_sound: "Ovozsiz: {}", "Без звука: {}", "No sound: {}";
    resuming: "Davom ettirilmoqda  {}", "Продолжаем с {}", "Resuming at {}";
    last_video: "Oxirgi video", "Это последнее видео", "This is the last video";
    first_video: "Birinchi video", "Это первое видео", "This is the first video";
    shuffle_on: "Aralash ijro yoqildi", "Вперемешку: вкл.", "Shuffle on";
    shuffle_off: "Aralash ijro o‘chirildi", "Вперемешку: выкл.", "Shuffle off";
    range_loop: "A–B takror: {} – {}", "Повтор A–B: {} – {}", "Repeat A–B: {} – {}";
    range_off: "A–B bekor qilindi", "Отрезок A–B снят", "A–B cleared";
    no_chapters: "Boblar yo‘q", "Глав нет", "No chapters";
    last_chapter: "Oxirgi bob", "Последняя глава", "Last chapter";
    chapter: "Bob: {}", "Глава: {}", "Chapter: {}";
    audio: "Audio: {}", "Звук: {}", "Audio: {}";
    no_audio: "Audio yo‘q", "Звука нет", "No audio";
    one_audio: "Bitta audio trek bor", "Звуковая дорожка одна", "There is only one audio track";
    zoom: "Masshtab {}%", "Масштаб {}%", "Zoom {}%";
    aspect: "Nisbat: {}", "Формат: {}", "Aspect: {}";
    turned: "Burish {}°", "Поворот {}°", "Rotation {}°";
    turned_mirrored: "Burish {}°, ko‘zgu aksi", "Поворот {}°, зеркально", "Rotation {}°, mirrored";
    speed: "Tezlik {}", "Скорость {}", "Speed {}";
    muted: "Ovoz o‘chirildi", "Звук выключен", "Muted";
    subtitle: "Subtitr: {}", "Субтитры: {}", "Subtitles: {}";
    subtitle_unreadable: "Subtitr o‘qilmadi", "Не удалось прочитать субтитры", "Cannot read these subtitles";
    subtitle_none: "Subtitr yo‘q", "Субтитров нет", "No subtitles";
    subtitle_off: "Subtitr o‘chirildi", "Субтитры выключены", "Subtitles off";
    subtitle_delay: "Subtitr kechikishi {} s", "Задержка субтитров {} с", "Subtitle delay {} s";
    track: "Trek {}", "Дорожка {}", "Track {}";
    shot_failed: "Kadrni rasmga olib bo‘lmadi", "Не удалось снять кадр", "Cannot capture this frame";
    shot_saved: "Kadr saqlandi: {}", "Кадр сохранён: {}", "Frame saved: {}";
    shot_copied: "Kadr saqlandi va nusxalandi: {}", "Кадр сохранён и скопирован: {}", "Frame saved and copied: {}";
    shot_unsaved: "Rasm saqlanmadi: {}", "Кадр не сохранён: {}", "Frame not saved: {}";
    no_pictures_folder: "rasmlar papkasi topilmadi", "папка изображений не найдена", "no pictures folder";

    // Settings panel.
    tab_playback: "Ijro", "Плеер", "Playback";
    tab_picture: "Rasm", "Картинка", "Picture";
    tab_sound: "Ovoz", "Звук", "Sound";
    tab_subtitles: "Subtitr", "Субтитры", "Subtitles";
    tab_general: "Umumiy", "Общие", "General";
    when_over: "Video tugagach  R", "Когда видео закончится  R", "When a video ends  R";
    repeat_next: "Ketma-ket", "Подряд", "Next";
    repeat_all: "Hammasi", "Все", "All";
    repeat_one: "Bittasi", "Одно", "One";
    repeat_stop: "To‘xtash", "Стоп", "Stop";
    order_row: "Tartib  X", "Порядок  X", "Order  X";
    in_order: "Nomi bo‘yicha", "По имени", "By name";
    speed_row: "Tezlik  [ ]", "Скорость  [ ]", "Speed  [ ]";
    seek_short: "Sakrash  ← →", "Перемотка  ← →", "Skip  ← →";
    seek_long: "Uzoq sakrash  Shift / J L", "Длинная перемотка  Shift / J L", "Long skip  Shift / J L";
    seek_mode: "Sakrash rejimi", "Точность перемотки", "Skip accuracy";
    seek_auto: "Avto", "Авто", "Auto";
    seek_exact: "Aniq", "Точно", "Exact";
    seek_fast: "Tez", "Быстро", "Fast";
    language_auto: "Avto", "Авто", "Auto";
    aspect_row: "Ekranga joylash  Z", "Размер картинки  Z", "Fit to window  Z";
    aspect_fit: "Asl", "Весь", "Fit";
    aspect_fill: "To‘la", "Залить", "Fill";
    aspect_stretch: "Cho‘zish", "Тянуть", "Stretch";
    rotation_row: "Burish  T", "Поворот  T", "Rotation  T";
    mirror_row: "Ko‘zgu aksi  E", "Зеркально  E", "Mirror  E";
    on: "Yoniq", "Вкл.", "On";
    brightness: "Yorqinlik", "Яркость", "Brightness";
    contrast: "Kontrast, %", "Контраст, %", "Contrast, %";
    saturation: "Rang to‘yinganligi, %", "Насыщенность, %", "Saturation, %";
    volume_step: "Ovoz qadami  ↑ ↓", "Шаг громкости  ↑ ↓", "Volume step  ↑ ↓";
    audio_track: "Audio trek  A", "Звуковая дорожка  A", "Audio track  A";
    subtitle_row: "Subtitr  V", "Субтитры  V", "Subtitles  V";
    off: "O‘chiq", "Выкл.", "Off";
    size: "Hajmi", "Размер", "Size";
    size_small: "Kichik", "Мелкий", "Small";
    size_medium: "O‘rta", "Средний", "Medium";
    size_large: "Katta", "Крупный", "Large";
    size_huge: "Ulkan", "Огромный", "Huge";
    background: "Orqa fon", "Фон", "Background";
    background_none: "Fonsiz", "Без фона", "None";
    background_black: "Qora fon", "Чёрный", "Black";
    delay_row: "Kechikish, s  G H", "Задержка, с  G H", "Delay, s  G H";

    // What happens at the end, in full.
    then_next: "Ketma-ket ijro", "Воспроизведение подряд", "Play in order";
    then_all: "Hammasini takrorlash", "Повторять все", "Repeat all";
    then_one: "Bitta videoni takrorlash", "Повторять одно видео", "Repeat one video";
    then_stop: "Video tugagach to‘xtash", "Остановиться в конце", "Stop at the end";

    // Technical details.
    info_frames: "Kadrlar: {} fps faylda, {} ekranda, {} kechikkan", "Кадры: {} fps в файле, {} на экране, опоздало {}", "Frames: {} fps in the file, {} on screen, {} late";
    info_audio: "Audio: {} {} Hz, {} kanal", "Звук: {} {} Гц, каналов: {}", "Audio: {} {} Hz, {} channels";
    info_time: "Vaqt: {}, tezlik {}", "Время: {}, скорость {}", "Time: {}, speed {}";

    // Buttons.
    previous_video: "Oldingi video (P)", "Предыдущее видео (P)", "Previous video (P)";
    next_video: "Keyingi video (N)", "Следующее видео (N)", "Next video (N)";
    back: "Orqaga (←)", "Назад (←)", "Back (←)";
    forward: "Oldinga (→)", "Вперёд (→)", "Forward (→)";
    play: "Ijro (Space)", "Играть (Space)", "Play (Space)";
    pause: "Pauza (Space)", "Пауза (Space)", "Pause (Space)";
    mute: "Ovozni o‘chirish (M)", "Выключить звук (M)", "Mute (M)";
    unmute: "Ovozni yoqish (M)", "Включить звук (M)", "Unmute (M)";
    range_a: "A nuqta: oraliq shu yerdan boshlansin (B)", "Точка A: начало отрезка здесь (B)", "Point A: start the range here (B)";
    range_b: "B nuqta: oraliq shu yerda tugasin (B)", "Точка B: конец отрезка здесь (B)", "Point B: end the range here (B)";
    range_clear: "A–B oraliqni bekor qilish (B)", "Снять отрезок A–B (B)", "Clear the A–B range (B)";
    list_button: "Ro‘yxat (Tab)", "Список (Tab)", "List (Tab)";
    shot_button: "Kadrni rasmga olish (C)", "Сохранить кадр (C)", "Save this frame (C)";
    settings_button: "Sozlamalar (S)", "Настройки (S)", "Settings (S)";
    fullscreen: "To‘liq ekran (F)", "Во весь экран (F)", "Fullscreen (F)";
    speed_button: "Tezlik ([ ])", "Скорость ([ ])", "Speed ([ ])";
    subtitles_button: "Subtitrlar (V: yoqish, o‘chirish)", "Субтитры (V: вкл., выкл.)", "Subtitles (V: on, off)";
    show_remaining: "Qolgan vaqtni ko‘rsatish", "Показать оставшееся время", "Show the time left";
    show_length: "Davomiyligini ko‘rsatish", "Показать длительность", "Show the length";
    windowed: "Oynaga qaytish (F)", "Вернуться в окно (F)", "Leave fullscreen (F)";

    // Menu of the right button; the rest of its names are above.
    new_window: "Yangi oyna", "Новое окно", "New window";
    menu_list: "Videolar ro‘yxati", "Список видео", "List of videos";
    menu_range: "A–B oraliq", "Отрезок A–B", "A–B range";
    menu_shot: "Kadrni saqlash", "Сохранить кадр", "Save this frame";
    menu_fullscreen: "To‘liq ekran", "Во весь экран", "Fullscreen";
    menu_windowed: "Oynaga qaytish", "Вернуться в окно", "Leave fullscreen";
    menu_settings: "Sozlamalar", "Настройки", "Settings";
    menu_mute: "Ovozsiz", "Без звука", "Mute";
    turn_right: "O‘ngga burish", "Повернуть вправо", "Turn right";
    turn_left: "Chapga burish", "Повернуть влево", "Turn left";
    turn_half: "Teskari qilish", "Перевернуть", "Turn upside down";
    mirror_sides: "Ko‘zgu: chap–o‘ng", "Отразить слева направо", "Mirror left to right";
    mirror_top: "Ko‘zgu: tepa–past", "Отразить сверху вниз", "Mirror top to bottom";
    zoom_in: "Yaqinlashtirish", "Приблизить", "Zoom in";
    zoom_out: "Uzoqlashtirish", "Отдалить", "Zoom out";
    picture_reset: "Asl holiga qaytarish", "Вернуть как было", "Reset the picture";
    picture_was_reset: "Rasm asl holida", "Картинка без изменений", "Picture reset";
    subtitles_earlier: "Ertaroq", "Раньше", "Earlier";
    subtitles_later: "Kechroq", "Позже", "Later";
    menu_info: "Texnik ma’lumot", "Технические сведения", "Technical details";
    quit: "Chiqish", "Выход", "Quit";

    // Playlist and help.
    list: "Ro‘yxat", "Список", "List";
    shuffle: "Aralash", "Вперемешку", "Shuffle";
    unplayable: "ochib bo‘lmaydi", "не открывается", "cannot be opened";
    keys: "Klavishlar", "Клавиши", "Keys";

    // Start screen and file chooser.
    choosing: "Tanlanmoqda…", "Выбираем…", "Choosing…";
    open_video: "Videoni ochish", "Открыть видео", "Open a video";
    welcome_hint: "yoki faylni shu yerga tashlang  ·  Ctrl+O  ·  Ctrl+V internet manzili", "или перетащите файл сюда  ·  Ctrl+O  ·  Ctrl+V адрес из интернета", "or drop a file here  ·  Ctrl+O  ·  Ctrl+V an address from the web";
    recent: "So‘nggi videolar", "Недавние видео", "Recent videos";
    resume_from: "{}  dan", "с {}", "from {}";
    videos: "Videolar", "Видео", "Videos";
    subtitles: "Subtitrlar", "Субтитры", "Subtitles";
}

/// Keys and what they do.
const HELP: [(&str, [&str; 3]); 29] = [
    ("Space, K", ["ijro / pauza", "играть / пауза", "play / pause"]),
    ("← →", ["qisqa sakrash", "перемотка", "skip"]),
    ("Shift+← →, J L", ["uzoq sakrash", "длинная перемотка", "long skip"]),
    ("Ctrl+← →", ["oldingi / keyingi bob", "предыдущая / следующая глава", "previous / next chapter"]),
    (", .", ["bitta kadr orqaga / oldinga", "на кадр назад / вперёд", "one frame back / forward"]),
    ("0-9, Home", ["0-90 % ga, boshiga", "к 0-90 %, в начало", "to 0-90 %, to the start"]),
    ("N P", ["keyingi / oldingi video", "следующее / предыдущее видео", "next / previous video"]),
    ("R", ["takrorlash rejimi", "режим повтора", "repeat mode"]),
    ("X", ["aralash ijro", "вперемешку", "shuffle"]),
    ("B", ["A–B oraliq: boshi, oxiri, bekor", "отрезок A–B: начало, конец, снять", "A–B range: start, end, clear"]),
    ("Tab", ["videolar ro‘yxati", "список видео", "list of videos"]),
    ("[ ] \\", ["sekinroq, tezroq, odatdagi tezlik", "медленнее, быстрее, обычная", "slower, faster, normal speed"]),
    ("↑ ↓, M", ["ovoz, ovozsiz", "громкость, без звука", "volume, mute"]),
    ("A", ["keyingi audio trek", "следующая звуковая дорожка", "next audio track"]),
    ("V, Shift+V", ["subtitr, keyingi subtitr", "субтитры, следующие", "subtitles, next subtitles"]),
    ("G H", ["subtitr ertaroq / kechroq", "субтитры раньше / позже", "subtitles earlier / later"]),
    ("Z", ["ekranga joylash", "размер картинки", "fit to window"]),
    ("Ctrl + − 0", ["masshtab (yoki Ctrl+g‘ildirak)", "масштаб (или Ctrl+колесо)", "zoom (or Ctrl+wheel)"]),
    ("T, Shift+T", ["o‘ngga / chapga burish", "повернуть вправо / влево", "turn right / left"]),
    ("E, Shift+E", ["ko‘zgu: yon / tepa-past", "отразить по сторонам / сверху вниз", "mirror sideways / top to bottom"]),
    ("C", ["kadrni rasmga olish", "сохранить кадр", "save this frame"]),
    ("I", ["texnik ma’lumot", "технические сведения", "technical details"]),
    ("S", ["sozlamalar", "настройки", "settings"]),
    ("F", ["to‘liq ekran", "во весь экран", "fullscreen"]),
    ("Ctrl+O, Ctrl+N", ["ochish, yangi oyna", "открыть, новое окно", "open, new window"]),
    ("Ctrl+V", ["buferdagi manzilni ochish", "открыть адрес из буфера", "open the address on the clipboard"]),
    ("Right click", ["menyu", "меню", "menu"]),
    ("F1, ?", ["shu yordam", "эта справка", "this help"]),
    ("Q, Esc", ["chiqish", "выход", "quit"]),
];

pub fn help() -> impl ExactSizeIterator<Item = (&'static str, &'static str)> {
    let l = current() as usize;
    HELP.iter().map(move |(key, what)| (*key, what[l]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn languages_have_the_same_blanks() {
        for (name, row) in ROWS {
            let blanks = row.map(|s| s.matches("{}").count());
            assert!(blanks.iter().all(|&n| n == blanks[0]), "{name}: {blanks:?}");
            assert!(row.iter().all(|s| !s.trim().is_empty()), "{name}");
        }
    }

    #[test]
    fn numbers_match_the_tables() {
        for (i, l) in Lang::ALL.into_iter().enumerate() {
            assert_eq!(l as usize, i);
            assert_eq!(words(l).play, ROWS.iter().find(|r| r.0 == "play").unwrap().1[i]);
        }
    }

    #[test]
    fn blanks_are_filled_in_order() {
        assert_eq!(fill("{} ochilmadi: {}", &[&"a.mp4", &7]), "a.mp4 ochilmadi: 7");
        assert_eq!(fill("no blanks", &[&1]), "no blanks");
        assert_eq!(fill("{} {}", &[&1]), "1 ");
        // Braces in what is filled in are left alone.
        assert_eq!(fill("{}: {}", &[&"{}", &"x"]), "{}: x");
    }

    #[test]
    fn locales() {
        assert_eq!(Lang::of_locale("uz_UZ.UTF-8"), Lang::Uz);
        assert_eq!(Lang::of_locale("uz_UZ@cyrillic"), Lang::Uz);
        assert_eq!(Lang::of_locale("ru"), Lang::Ru);
        assert_eq!(Lang::of_locale("de_DE.UTF-8"), Lang::En);
        assert_eq!(Lang::of_locale("C"), Lang::En);
    }

    /// Nothing in the settings panel is cut off, in any language.
    #[test]
    fn labels_fit_their_buttons() {
        let column = |name: &str| ROWS.iter().find(|r| r.0 == name).unwrap().1;
        let groups: [&[&str]; 6] = [
            &["repeat_next", "repeat_all", "repeat_one", "repeat_stop"],
            &["seek_auto", "seek_exact", "seek_fast"],
            &["size_small", "size_medium", "size_large", "size_huge"],
            &["background_none", "background_black"],
            &["in_order", "shuffle"],
            // Next to 16:9 and 4:3.
            &["aspect_fit", "aspect_fill", "aspect_stretch", "off", "off"],
        ];
        let mut cut = Vec::new();
        for names in groups {
            let room = crate::ui::option_room(names.len());
            for word in names.iter().flat_map(|n| column(n)) {
                let width = velo_render::ui::word_width(word, 12.5);
                if width > room {
                    cut.push((word, width, room));
                }
            }
        }
        for word in column("language_auto").into_iter().chain(Lang::ALL.map(Lang::name)) {
            assert!(velo_render::ui::word_width(word, 12.5) <= crate::ui::option_room(Lang::ALL.len() + 1), "{word}");
        }
        let tabs = ["tab_playback", "tab_picture", "tab_sound", "tab_subtitles", "tab_general"];
        assert_eq!(tabs.len(), crate::ui::TABS);
        for word in tabs.iter().flat_map(|n| column(n)) {
            let (width, room) = (velo_render::ui::word_width(word, 13.0), crate::ui::tab_room());
            if width > room {
                cut.push((word, width, room));
            }
        }
        assert!(cut.is_empty(), "{cut:?}");
    }

    /// Every letter used has a shape in the built-in font.
    #[test]
    fn the_font_has_every_letter() {
        let all = ROWS.iter().map(|r| r.1).chain(HELP.iter().map(|h| h.1)).flatten().chain(HELP.iter().map(|h| h.0));
        let missing: std::collections::BTreeSet<char> =
            all.chain(Lang::ALL.map(Lang::name)).flat_map(str::chars).filter(|&c| !velo_render::ui::has_letter(c)).collect();
        assert!(missing.is_empty(), "{missing:?}");
    }
}
