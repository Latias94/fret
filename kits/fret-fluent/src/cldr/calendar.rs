//! Gregorian calendar labels projected from Unicode CLDR 48.0.0.

#[derive(Debug)]
pub struct CalendarData {
    pub locale: &'static str,
    pub weekdays_short: [&'static str; 7],
    pub weekdays_full: [&'static str; 7],
    pub months: [&'static str; 12],
    pub am: &'static str,
    pub pm: &'static str,
    /// Gregorian era abbreviations in BCE, CE order.
    pub eras: [&'static str; 2],
    /// Zero-based weekday index with Monday at zero.
    pub first_day_of_week: u8,
}

impl CalendarData {
    /// Resolves the case-insensitive primary language, falling back to `en-US`.
    pub fn for_locale(locale: &str) -> &'static Self {
        let primary = language(locale);
        CALENDARS
            .iter()
            .find(|data| language(data.locale).eq_ignore_ascii_case(primary))
            .unwrap_or(&CALENDARS[0])
    }
}

pub(super) fn language(locale: &str) -> &str {
    locale.split(['-', '_']).next().unwrap_or_default()
}

static CALENDARS: &[CalendarData] = &[
    CalendarData {
        locale: "en-US",
        weekdays_short: ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"],
        weekdays_full: [
            "Monday",
            "Tuesday",
            "Wednesday",
            "Thursday",
            "Friday",
            "Saturday",
            "Sunday",
        ],
        months: [
            "January",
            "February",
            "March",
            "April",
            "May",
            "June",
            "July",
            "August",
            "September",
            "October",
            "November",
            "December",
        ],
        am: "AM",
        pm: "PM",
        eras: ["BC", "AD"],
        first_day_of_week: 6,
    },
    #[cfg(feature = "locale-zh-cn")]
    CalendarData {
        locale: "zh-CN",
        weekdays_short: ["周一", "周二", "周三", "周四", "周五", "周六", "周日"],
        weekdays_full: [
            "星期一",
            "星期二",
            "星期三",
            "星期四",
            "星期五",
            "星期六",
            "星期日",
        ],
        months: [
            "一月",
            "二月",
            "三月",
            "四月",
            "五月",
            "六月",
            "七月",
            "八月",
            "九月",
            "十月",
            "十一月",
            "十二月",
        ],
        am: "上午",
        pm: "下午",
        eras: ["公元前", "公元"],
        first_day_of_week: 0,
    },
    #[cfg(feature = "locale-ja-jp")]
    CalendarData {
        locale: "ja-JP",
        weekdays_short: ["月", "火", "水", "木", "金", "土", "日"],
        weekdays_full: [
            "月曜日",
            "火曜日",
            "水曜日",
            "木曜日",
            "金曜日",
            "土曜日",
            "日曜日",
        ],
        months: [
            "1月", "2月", "3月", "4月", "5月", "6月", "7月", "8月", "9月", "10月", "11月", "12月",
        ],
        am: "午前",
        pm: "午後",
        eras: ["紀元前", "西暦"],
        first_day_of_week: 6,
    },
    #[cfg(feature = "locale-de-de")]
    CalendarData {
        locale: "de-DE",
        weekdays_short: ["Mo.", "Di.", "Mi.", "Do.", "Fr.", "Sa.", "So."],
        weekdays_full: [
            "Montag",
            "Dienstag",
            "Mittwoch",
            "Donnerstag",
            "Freitag",
            "Samstag",
            "Sonntag",
        ],
        months: [
            "Januar",
            "Februar",
            "März",
            "April",
            "Mai",
            "Juni",
            "Juli",
            "August",
            "September",
            "Oktober",
            "November",
            "Dezember",
        ],
        am: "AM",
        pm: "PM",
        eras: ["v. Chr.", "n. Chr."],
        first_day_of_week: 0,
    },
    #[cfg(feature = "locale-fr-fr")]
    CalendarData {
        locale: "fr-FR",
        weekdays_short: ["lun.", "mar.", "mer.", "jeu.", "ven.", "sam.", "dim."],
        weekdays_full: [
            "lundi", "mardi", "mercredi", "jeudi", "vendredi", "samedi", "dimanche",
        ],
        months: [
            "janvier",
            "février",
            "mars",
            "avril",
            "mai",
            "juin",
            "juillet",
            "août",
            "septembre",
            "octobre",
            "novembre",
            "décembre",
        ],
        am: "AM",
        pm: "PM",
        eras: ["av. J.-C.", "ap. J.-C."],
        first_day_of_week: 0,
    },
    #[cfg(feature = "locale-es-es")]
    CalendarData {
        locale: "es-ES",
        weekdays_short: ["lun", "mar", "mié", "jue", "vie", "sáb", "dom"],
        weekdays_full: [
            "lunes",
            "martes",
            "miércoles",
            "jueves",
            "viernes",
            "sábado",
            "domingo",
        ],
        months: [
            "enero",
            "febrero",
            "marzo",
            "abril",
            "mayo",
            "junio",
            "julio",
            "agosto",
            "septiembre",
            "octubre",
            "noviembre",
            "diciembre",
        ],
        am: "a.\u{202f}m.",
        pm: "p.\u{202f}m.",
        eras: ["a. C.", "d. C."],
        first_day_of_week: 0,
    },
    #[cfg(feature = "locale-ar-eg")]
    CalendarData {
        locale: "ar-EG",
        weekdays_short: [
            "الاثنين",
            "الثلاثاء",
            "الأربعاء",
            "الخميس",
            "الجمعة",
            "السبت",
            "الأحد",
        ],
        weekdays_full: [
            "الاثنين",
            "الثلاثاء",
            "الأربعاء",
            "الخميس",
            "الجمعة",
            "السبت",
            "الأحد",
        ],
        months: [
            "يناير",
            "فبراير",
            "مارس",
            "أبريل",
            "مايو",
            "يونيو",
            "يوليو",
            "أغسطس",
            "سبتمبر",
            "أكتوبر",
            "نوفمبر",
            "ديسمبر",
        ],
        am: "ص",
        pm: "م",
        eras: ["ق.م", "م"],
        first_day_of_week: 5,
    },
];
