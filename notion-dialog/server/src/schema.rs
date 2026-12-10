//! Every attribute the app writes to dialog. One place, so the data is
//! legible to anyone reading the repository directly.

pub const WORKSPACE: &str = "workspace";

pub const WS_NAME: &str = "notion.workspace/name";
pub const WS_ICON: &str = "notion.workspace/icon";

pub const TYPE: &str = "notion.block/type";
pub const PARENT: &str = "notion.block/parent";
pub const ORDER: &str = "notion.block/order";
pub const TEXT: &str = "notion.block/text";
pub const CHECKED: &str = "notion.block/checked";
pub const LANGUAGE: &str = "notion.block/language";
pub const ICON: &str = "notion.block/icon";
pub const URL: &str = "notion.block/url";
pub const COLOR: &str = "notion.block/color";
pub const CAPTION: &str = "notion.block/caption";
pub const TRASHED: &str = "notion.block/trashed";
pub const CREATED: &str = "notion.block/created";
pub const EDITED: &str = "notion.block/edited";

pub const COVER: &str = "notion.page/cover";
pub const COVER_POSITION: &str = "notion.page/cover-position";
pub const FULL_WIDTH: &str = "notion.page/full-width";
pub const SMALL_TEXT: &str = "notion.page/small-text";
pub const FONT: &str = "notion.page/font";
pub const FAVORITE: &str = "notion.page/favorite";
pub const LOCKED: &str = "notion.page/locked";
/// `board` makes a page a board: HTML items (notes, cards, stamps,
/// sections, frames) as its children instead of content blocks.
pub const LAYOUT: &str = "notion.page/layout";

/// A board item (`notion.block/type` = `board_item`, parented to the
/// board). `key` is the item's id on its board, `item` the item as JSON,
/// `target` the corpus item a card shows. Its plain text is kept in
/// `notion.block/text` so search finds it.
pub const BOARD_KEY: &str = "notion.board/key";
pub const BOARD_ITEM: &str = "notion.board/item";
pub const BOARD_TARGET: &str = "notion.board/target";

/// A handoff (`notion.block/type` = `handoff`, parented to its board): the
/// board section shipped to an agent as its spec, who shipped it and when,
/// the board's revision then, its status (shipped, returned, closed), and
/// the section the agent returned on the board.
pub const HANDOFF_SPEC: &str = "notion.handoff/spec";
pub const HANDOFF_STATUS: &str = "notion.handoff/status";
pub const HANDOFF_NOTE: &str = "notion.handoff/note";
pub const HANDOFF_REVISION: &str = "notion.handoff/revision";
pub const HANDOFF_SHIPPED_BY: &str = "notion.handoff/shipped-by";
pub const HANDOFF_SHIPPED_AT: &str = "notion.handoff/shipped-at";
pub const HANDOFF_RETURNED_BY: &str = "notion.handoff/returned-by";
pub const HANDOFF_RETURNED_AT: &str = "notion.handoff/returned-at";
pub const HANDOFF_RETURN: &str = "notion.handoff/return";

/// A member: a person or an agent that changes the workspace. Each writes
/// with its own key, `key`, so history names it as the issuer of what it
/// wrote. An agent's `owner` is the person who connected it. `removed` is
/// set when its access is revoked; its past changes stay attributed.
pub const MEMBER_NAME: &str = "notion.member/name";
pub const MEMBER_KIND: &str = "notion.member/kind";
pub const MEMBER_OWNER: &str = "notion.member/owner";
pub const MEMBER_KEY: &str = "notion.member/key";
pub const MEMBER_JOINED: &str = "notion.member/joined";
pub const MEMBER_REMOVED: &str = "notion.member/removed";

pub const DB_INLINE: &str = "notion.database/inline";

pub const PROP_DATABASE: &str = "notion.property/database";
pub const PROP_NAME: &str = "notion.property/name";
pub const PROP_TYPE: &str = "notion.property/type";
pub const PROP_ORDER: &str = "notion.property/order";
pub const PROP_OPTIONS: &str = "notion.property/options";
pub const PROP_FORMAT: &str = "notion.property/format";
pub const PROP_RELATION: &str = "notion.property/relation";
pub const PROP_FORMULA: &str = "notion.property/formula";

pub const VIEW_DATABASE: &str = "notion.view/database";
pub const VIEW_NAME: &str = "notion.view/name";
pub const VIEW_TYPE: &str = "notion.view/type";
pub const VIEW_ORDER: &str = "notion.view/order";
pub const VIEW_CONFIG: &str = "notion.view/config";

pub const CELL_PREFIX: &str = "notion.cell/";

pub const COMMENT_TARGET: &str = "notion.comment/target";
pub const COMMENT_TEXT: &str = "notion.comment/text";
pub const COMMENT_CREATED: &str = "notion.comment/created";
pub const COMMENT_RESOLVED: &str = "notion.comment/resolved";

pub const BLOCK_TYPES: &[&str] = &[
    "paragraph",
    "heading_1",
    "heading_2",
    "heading_3",
    "bulleted_list",
    "numbered_list",
    "to_do",
    "toggle",
    "quote",
    "callout",
    "divider",
    "code",
    "image",
    "bookmark",
    "equation",
    "table_of_contents",
    "table",
    "table_row",
    "page",
    "database",
];

pub const PROPERTY_TYPES: &[&str] = &[
    "title",
    "text",
    "number",
    "select",
    "multi_select",
    "status",
    "date",
    "checkbox",
    "url",
    "email",
    "phone",
    "relation",
    "formula",
    "created_time",
    "last_edited_time",
];

pub const VIEW_TYPES: &[&str] = &["table", "board", "list", "gallery", "calendar"];

pub const COLORS: &[&str] = &[
    "default", "gray", "brown", "orange", "yellow", "green", "blue", "purple", "pink", "red",
];

pub fn cell(property: &str) -> String {
    format!("{CELL_PREFIX}{property}")
}
