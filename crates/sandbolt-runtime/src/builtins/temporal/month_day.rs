use super::partial_date;
use super::*;

pub(super) const REFERENCE_YEAR: i32 = 1972;

pub(in crate::builtins) static MONTH_DAY: [Native; 11] = [
    Native::constructor("PlainMonthDay", 2, partial_date::construct::<false>),
    Native::getter("calendarId", partial_date::get_field::<false, 0>),
    Native::getter("monthCode", partial_date::get_field::<false, 4>),
    Native::getter("day", partial_date::get_field::<false, 5>),
    Native::method("with", 1, partial_date::with::<false>),
    Native::method("equals", 1, partial_date::equals::<false>),
    Native::method("toString", 0, partial_date::to_string::<false, true>),
    #[cfg(not(feature = "intl-datetime"))]
    Native::method("toLocaleString", 0, partial_date::to_string::<false, false>),
    #[cfg(feature = "intl-datetime")]
    Native::method(
        "toLocaleString",
        0,
        locale_string::<{ LocaleKind::MonthDay as u8 }>,
    ),
    Native::method("toJSON", 0, partial_date::to_string::<false, false>),
    Native::method("valueOf", 0, value_of),
    Native::method("toPlainDate", 1, partial_date::to_plain_date::<false>),
];

pub(in crate::builtins) static MONTH_DAY_STATICS: [Native; 1] =
    [Native::method("from", 1, partial_date::from::<false>)];

pub(super) fn install<'s>(ctx: &mut ExecCtx<'_, 's>, namespace: Handle<'s>) -> JsResult<()> {
    install_class(
        ctx,
        namespace,
        family::PLAIN_MONTH_DAY,
        family::PLAIN_MONTH_DAY_PROTO,
        "Temporal.PlainMonthDay",
        &MONTH_DAY,
        &MONTH_DAY_STATICS,
    )
}
