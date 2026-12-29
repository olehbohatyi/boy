//! The phrases that are always the same. Each has 19 characters, like a line of the
//! help. What has a name, a version or a path in it is where it is used, on a short line
//! of its own.

macro_rules! phrases {
    ($($name:ident = $text:literal;)*) => {
        $(pub const $name: &str = $text;)*
        #[cfg(test)]
        const ALL: &[&str] = &[$($text),*];
    };
}

phrases! {
    // How it is.
    LOOKING = "looking for updates";
    FRESH = "everything is fresh";
    NONE_INSERTED = "nothing is inserted";
    NONE_FOUND = "no program is found";
    NO_PROGRAM = "there is no program";
    ANOTHER_BOY = "another boy is busy";
    IN_ORDER = "every file in place";
    KEPT = "it is kept as it is";
    AS_USUAL = "it updates as usual";
    LEFT_OVER = "these are left over";
    GONE = "it was already gone";
    IN_PLACE = "it is left in place";
    // Questions.
    OLD_REMAIN = "old versions remain";
    CLEAR_OLD = "clear old versions?";
    TO_TRASH = "move them to Trash?";
    TAKE_OVER = "take over this app?";
    REPLACE = "take over, replace?";
    TELL = "tell about updates?";
    MUTE = "mute update notice?";
    UPDATE_KEPT = "it is kept, update?";
    REMOVE_BOY = "remove boy, really?";
    NOBODY = "nobody to ask, kept";
    // What is wrong.
    STOPPED = "stopped by the user";
    NO_SUM = "checksum is missing";
    UNVERIFIED = "inserted unverified";
    BY_SIGNATURE = "signature checks it";
    MISMATCH = "a checksum mismatch";
    SIGNATURES = "signatures mismatch";
    OLD_APP = "the old app is kept";
    DAMAGED = "the file is damaged";
    LAST_COPY = "using the last copy";
    OTHER_TOOL = "trying another tool";
    NO_RELEASE = "there is no release";
    NOT_BY_BOY = "not inserted by boy";
    SOME_FAILED = "some updates failed";
    SOME_INSERTS = "some inserts failed";
    SOME_REMOVES = "some removes failed";
    PATH_FIRST = "PATH has that first";
    REST_REMOVED = "the rest is removed";
    UNCHANGED = "nothing has changed";
    TOO_MANY = "too many words here";
    NO_NAME = "the name is missing";
    // What to do next.
    CHECK_NET = "check your internet";
    TRY_LATER = "please try it later";
    NOT_FOUND = "release isn't found";
    LAST_ONE = "the last release is";
    OTHER_VERSION = "try another version";
    CHECK_SIGNER = "check who signed it";
    MOVE_IT = "move it, then retry";
    QUIT_IT = "quit it, then retry";
    REPAIR_ALL = "boy u to repair all";
    LIST_ALL = "boy l for full list";
    FROM_BOY = "to have it from boy";
    RESTART = "restart the Mac now";
    GET_BACK = "to get it back, run";
    NEW_TERMINAL = "open a new terminal";
    PATH_ORDER = "check order in PATH";
    CLEAR_THEM = "clear them yourself";
    SHELL_NEEDS = "your shell needs it";
    SEE_LISTED = "boy l to see others";
    SEE_SEARCH = "boy s to see others";
    SEE_HELP = "run boy to see help";
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_phrase_has_19_characters() {
        for text in super::ALL {
            assert_eq!(text.chars().count(), 19, "{text}");
        }
    }
}
