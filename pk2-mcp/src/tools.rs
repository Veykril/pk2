use std::path::PathBuf;

use pk2_ops::{Inspect, Modify, PathArg, Text, Transfer};
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::CallToolResult;
use rmcp::schemars::JsonSchema;
use rmcp::{ErrorData, tool, tool_router};
use serde::Deserialize;

use crate::{Action, Page, Server};

type ToolResult = Result<CallToolResult, ErrorData>;

#[derive(Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
struct OpenArgs {
    /// Name used to refer to this open archive in subsequent calls.
    name: String,
    /// Host path to the archive, under a configured archive root.
    path: PathBuf,
}

#[derive(Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
struct ArchiveArgs {
    /// Name of an open archive.
    archive: String,
}

#[derive(Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
struct ArchiveQuery {
    /// Name of an open archive.
    archive: String,
    #[serde(flatten)]
    page: Page,
}

#[derive(Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
struct PathQuery {
    /// Name of an open archive.
    archive: String,
    /// Absolute archive path, defaulting to /.
    #[serde(default)]
    #[schemars(with = "String")]
    path: PathArg,
    #[serde(flatten)]
    page: Page,
}

#[derive(Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
struct TreeArgs {
    /// Name of an open archive.
    archive: String,
    /// Absolute archive path, defaulting to /.
    #[serde(default)]
    #[schemars(with = "String")]
    path: PathArg,
    /// Maximum depth below the selected path; zero shows only that path.
    depth: Option<usize>,
    #[serde(flatten)]
    page: Page,
}

#[derive(Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
struct StatArgs {
    /// Name of an open archive.
    archive: String,
    /// Absolute archive paths to inspect.
    #[schemars(with = "Vec<String>", length(min = 1))]
    paths: Vec<PathArg>,
    #[serde(flatten)]
    page: Page,
}

#[derive(Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
struct GlobArgs {
    /// Name of an open archive.
    archive: String,
    /// Case-insensitive archive path patterns. * matches within a component; ** recurses.
    #[schemars(length(min = 1))]
    patterns: Vec<String>,
    #[serde(flatten)]
    page: Page,
}

#[derive(Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
struct ReadArgs {
    /// Name of an open archive.
    archive: String,
    /// Absolute archive path to a text file.
    #[schemars(with = "String")]
    path: PathArg,
    /// Inclusive one-based line range [start, end]; cannot be combined with tail.
    lines: Option<[usize; 2]>,
    /// Show only the last N lines; cannot be combined with lines.
    tail: Option<usize>,
    /// Encoding label for text without a BOM; defaults to UTF-8.
    encoding: Option<String>,
    #[serde(flatten)]
    page: Page,
}

#[derive(Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
struct GrepArgs {
    /// Name of an open archive.
    archive: String,
    /// Regular expression, or literal when fixed_strings is true.
    pattern: String,
    /// Absolute archive files and directories to search, defaulting to /.
    #[serde(default)]
    #[schemars(with = "Vec<String>")]
    paths: Vec<PathArg>,
    /// Restrict results to files matching these archive path globs.
    #[serde(default)]
    glob: Vec<String>,
    /// Match a literal string instead of a regular expression.
    #[serde(default)]
    fixed_strings: bool,
    /// Number of lines of context before and after each match.
    #[serde(default)]
    context: usize,
    /// Return only paths with matches; cannot be combined with count.
    #[serde(default)]
    files_with_matches: bool,
    /// Count matching lines per matching file; cannot be combined with files_with_matches.
    #[serde(default)]
    count: bool,
    /// Ignore case when matching the pattern.
    #[serde(default)]
    ignore_case: bool,
    /// Encoding label for files without a BOM; defaults to UTF-8.
    encoding: Option<String>,
    #[serde(flatten)]
    page: Page,
}

#[derive(Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
struct HexArgs {
    /// Name of an open archive.
    archive: String,
    /// Absolute archive path to inspect.
    #[schemars(with = "String")]
    path: PathArg,
    /// Zero-based byte offset, defaulting to 0.
    #[serde(default)]
    offset: u64,
    /// Maximum number of bytes to inspect, defaulting through EOF.
    length: Option<u64>,
    #[serde(flatten)]
    page: Page,
}

#[derive(Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
struct WriteArgs {
    /// Name of an open archive.
    archive: String,
    /// Absolute archive path to create or replace.
    #[schemars(with = "String")]
    path: PathArg,
    /// Exact UTF-8 text to write, including any desired trailing newline.
    content: String,
}

#[derive(Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
struct EditArgs {
    /// Name of an open archive.
    archive: String,
    /// Absolute archive path to a text file.
    #[schemars(with = "String")]
    path: PathArg,
    /// Exact text to replace.
    old: String,
    /// Replacement text.
    new: String,
    /// Replace every match instead of requiring a unique match.
    #[serde(default)]
    all: bool,
    /// Encoding label for text without a BOM; defaults to UTF-8.
    encoding: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
struct RelocateArgs {
    /// Name of an open archive.
    archive: String,
    /// Absolute archive path to an existing file or directory.
    #[schemars(with = "String")]
    source: PathArg,
    /// Absolute archive destination path, which must be unoccupied.
    #[schemars(with = "String")]
    dest: PathArg,
}

#[derive(Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
struct RemoveArgs {
    /// Name of an open archive.
    archive: String,
    /// Absolute archive paths to delete.
    #[schemars(with = "Vec<String>", length(min = 1))]
    paths: Vec<PathArg>,
}

#[derive(Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
struct ImportArgs {
    /// Name of an open archive.
    archive: String,
    /// Host file or directory under a configured transfer root.
    source: PathBuf,
    /// Absolute archive destination path.
    #[schemars(with = "String")]
    path: PathArg,
}

#[derive(Deserialize, JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
struct ExtractArgs {
    /// Name of an open archive.
    archive: String,
    /// Absolute archive paths to extract.
    #[schemars(with = "Vec<String>", length(min = 1))]
    paths: Vec<PathArg>,
    /// Host destination directory under a configured transfer root.
    to: PathBuf,
    /// Maximum subdirectory depth per selection; zero copies only immediate files.
    depth: Option<usize>,
    /// Restore file modification times when available.
    #[serde(default)]
    write_time: bool,
}

#[tool_router(vis = "pub(crate)")]
impl Server {
    #[tool(
        description = "Open a PK2 archive under an allowed archive root and assign it a session name."
    )]
    async fn pk2_open(
        &self,
        Parameters(OpenArgs { name, path }): Parameters<OpenArgs>,
    ) -> ToolResult {
        self.call(Action::Open { name, path }, Page::default()).await
    }

    #[tool(
        description = "List open archives and whether each has unsaved changes.",
        annotations(read_only_hint = true)
    )]
    async fn pk2_archives(&self, Parameters(page): Parameters<Page>) -> ToolResult {
        self.call(Action::Archives, page).await
    }

    #[tool(description = "Close an open archive. Save or discard any unsaved changes first.")]
    async fn pk2_close(
        &self,
        Parameters(ArchiveArgs { archive }): Parameters<ArchiveArgs>,
    ) -> ToolResult {
        self.call(Action::Close(archive), Page::default()).await
    }

    #[tool(description = "Commit an open archive's staged changes to its original file.")]
    async fn pk2_save(
        &self,
        Parameters(ArchiveArgs { archive }): Parameters<ArchiveArgs>,
    ) -> ToolResult {
        self.call(Action::Save(archive), Page::default()).await
    }

    #[tool(description = "Discard staged changes, keeping the original archive unchanged.")]
    async fn pk2_discard(
        &self,
        Parameters(ArchiveArgs { archive }): Parameters<ArchiveArgs>,
    ) -> ToolResult {
        self.call(Action::Discard(archive), Page::default()).await
    }

    #[tool(
        description = "Show additions, removals and content changes staged in an open archive.",
        annotations(read_only_hint = true)
    )]
    async fn pk2_diff(
        &self,
        Parameters(ArchiveQuery { archive, page }): Parameters<ArchiveQuery>,
    ) -> ToolResult {
        self.call(Action::Diff(archive), page).await
    }

    #[tool(
        description = "List immediate children of an archive directory.",
        annotations(read_only_hint = true)
    )]
    async fn pk2_ls(
        &self,
        Parameters(PathQuery { archive, path, page }): Parameters<PathQuery>,
    ) -> ToolResult {
        self.call(Action::Inspect(archive, Inspect::Ls { path }), page).await
    }

    #[tool(
        description = "List an archive path and its descendants in depth-first order.",
        annotations(read_only_hint = true)
    )]
    async fn pk2_tree(
        &self,
        Parameters(TreeArgs { archive, path, depth, page }): Parameters<TreeArgs>,
    ) -> ToolResult {
        self.call(Action::Inspect(archive, Inspect::Tree { path, depth }), page).await
    }

    #[tool(
        description = "Show entry types, sizes and UTC timestamps in argument order.",
        annotations(read_only_hint = true)
    )]
    async fn pk2_stat(
        &self,
        Parameters(StatArgs { archive, paths, page }): Parameters<StatArgs>,
    ) -> ToolResult {
        self.call(Action::Inspect(archive, Inspect::Stat { paths }), page).await
    }

    #[tool(
        description = "Match archive paths against case-insensitive globs.",
        annotations(read_only_hint = true)
    )]
    async fn pk2_glob(
        &self,
        Parameters(GlobArgs { archive, patterns, page }): Parameters<GlobArgs>,
    ) -> ToolResult {
        self.call(Action::Inspect(archive, Inspect::Glob { patterns }), page).await
    }

    #[tool(
        description = "Sum logical file sizes at or below an archive path.",
        annotations(read_only_hint = true)
    )]
    async fn pk2_du(
        &self,
        Parameters(PathQuery { archive, path, page }): Parameters<PathQuery>,
    ) -> ToolResult {
        self.call(Action::Inspect(archive, Inspect::Du { path }), page).await
    }

    #[tool(
        description = "Show archive encryption, size, entry counts and total file bytes.",
        annotations(read_only_hint = true)
    )]
    async fn pk2_info(
        &self,
        Parameters(ArchiveQuery { archive, page }): Parameters<ArchiveQuery>,
    ) -> ToolResult {
        self.call(Action::Inspect(archive, Inspect::Info {}), page).await
    }

    #[tool(
        description = "Check directory links, file bounds and readability of archive data.",
        annotations(read_only_hint = true)
    )]
    async fn pk2_verify(
        &self,
        Parameters(ArchiveQuery { archive, page }): Parameters<ArchiveQuery>,
    ) -> ToolResult {
        self.call(Action::Inspect(archive, Inspect::Verify {}), page).await
    }

    #[tool(
        description = "Show numbered lines from an archive text file.",
        annotations(read_only_hint = true)
    )]
    async fn pk2_read(
        &self,
        Parameters(ReadArgs { archive, path, lines, tail, encoding, page }): Parameters<ReadArgs>,
    ) -> ToolResult {
        self.call(Action::Text(archive, Text::Read { path, lines, tail, encoding }), page).await
    }

    #[tool(
        description = "Search archive files recursively, skipping binary or undecodable content.",
        annotations(read_only_hint = true)
    )]
    async fn pk2_grep(&self, Parameters(args): Parameters<GrepArgs>) -> ToolResult {
        let GrepArgs {
            archive,
            pattern,
            paths,
            glob,
            fixed_strings,
            context,
            files_with_matches,
            count,
            ignore_case,
            encoding,
            page,
        } = args;
        let grep = Text::Grep {
            pattern,
            paths,
            glob,
            fixed_strings,
            context,
            files_with_matches,
            count,
            ignore_case,
            encoding,
        };
        self.call(Action::Text(archive, grep), page).await
    }

    #[tool(
        description = "Show archive file bytes as hexadecimal and printable ASCII.",
        annotations(read_only_hint = true)
    )]
    async fn pk2_hex(
        &self,
        Parameters(HexArgs { archive, path, offset, length, page }): Parameters<HexArgs>,
    ) -> ToolResult {
        self.call(Action::Text(archive, Text::Hex { path, offset, length }), page).await
    }

    #[tool(description = "Stage creation or replacement of an archive file with exact UTF-8 text.")]
    async fn pk2_write(
        &self,
        Parameters(WriteArgs { archive, path, content }): Parameters<WriteArgs>,
    ) -> ToolResult {
        self.call(
            Action::Modify(archive, Modify::Write { path, content: Some(content) }),
            Page::default(),
        )
        .await
    }

    #[tool(description = "Stage replacement of an exact text match in an archive file.")]
    async fn pk2_edit(
        &self,
        Parameters(EditArgs { archive, path, old, new, all, encoding }): Parameters<EditArgs>,
    ) -> ToolResult {
        self.call(
            Action::Modify(archive, Modify::Edit { path, old, new, all, encoding }),
            Page::default(),
        )
        .await
    }

    #[tool(
        description = "Stage a copy of an archive file or directory tree to an unoccupied path."
    )]
    async fn pk2_cp(
        &self,
        Parameters(RelocateArgs { archive, source, dest }): Parameters<RelocateArgs>,
    ) -> ToolResult {
        self.call(Action::Modify(archive, Modify::Cp { source, dest }), Page::default()).await
    }

    #[tool(description = "Stage moving an archive file or directory tree to an unoccupied path.")]
    async fn pk2_mv(
        &self,
        Parameters(RelocateArgs { archive, source, dest }): Parameters<RelocateArgs>,
    ) -> ToolResult {
        self.call(Action::Modify(archive, Modify::Mv { source, dest }), Page::default()).await
    }

    #[tool(description = "Stage deletion of one or more archive files or directory trees.")]
    async fn pk2_rm(
        &self,
        Parameters(RemoveArgs { archive, paths }): Parameters<RemoveArgs>,
    ) -> ToolResult {
        self.call(Action::Modify(archive, Modify::Rm { paths }), Page::default()).await
    }

    #[tool(
        description = "Stage import of a host file or directory, merging directories and replacing files."
    )]
    async fn pk2_import(
        &self,
        Parameters(ImportArgs { archive, source, path }): Parameters<ImportArgs>,
    ) -> ToolResult {
        self.call(Action::Modify(archive, Modify::Import { source, path }), Page::default()).await
    }

    #[tool(
        description = "Extract archive files under a configured transfer root without replacing existing files."
    )]
    async fn pk2_extract(
        &self,
        Parameters(ExtractArgs { archive, paths, to, depth, write_time }): Parameters<ExtractArgs>,
    ) -> ToolResult {
        self.call(
            Action::Extract(archive, Transfer::Extract { paths, to, depth, write_time }),
            Page::default(),
        )
        .await
    }
}
