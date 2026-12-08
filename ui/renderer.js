/**
 * Picstome Sync renderer.
 *
 * A single `state` object is the source of truth; `render*` functions project
 * it onto the static DOM in index.html and never read back from it (except
 * for checkbox selections at the moment an action runs). Every backend call
 * goes through Tauri `invoke`; the backend pushes `app-state` and
 * `sync-progress` events.
 */
const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const state = {
    lang: "en",
    strings: null,
    config: {
        photosDir: "",
        lastRating: "1",
        apiBase: "",
        apiKind: "custom",
        appVersion: "",
        buildProfile: "",
    },
    mock: false,
    auth: { connected: false, name: null, email: null },
    galleries: [],
    galleryQuery: "",
    remoteGalleries: {
        page: 0,
        perPage: 25,
        items: [],
        meta: null,
        loading: false,
        error: null,
        requestId: 0,
    },
    recentGalleries: {
        loadedFor: null,
        loading: false,
        items: [],
        error: null,
    },
    currentGalleryId: null,
    /** Cover thumbnails of linked galleries: galleryId -> data: URL. */
    covers: {},
    /** Linked gallery ids the covers were last loaded for. */
    coversKey: null,
    /** Show every linked gallery instead of the most recent ones. */
    showAllLinked: false,
    /** Photographer's profile photo (data: URL) or null when there is none. */
    avatar: null,
    /** Account the avatar was last loaded for. */
    avatarFor: null,
    syncBusy: false,
    syncTarget: null,
    progress: null,
    report: null,
    rating: {
        open: false,
        files: [],
        value: "5",
        galleryId: null,
        photosDir: null,
        source: "link",
        favorites: [],
        busy: false,
        result: null,
    },
    syncLog: [],
    favorites: {
        open: false,
        galleryId: null,
        items: [],
        tab: "lightroom",
        query: "",
        busy: false,
        error: null,
    },
    confirm: {
        open: false,
        kind: "",
        title: "",
        message: "",
        confirmLabel: "",
        altLabel: "",
        cancelLabel: "",
        danger: true,
        resolve: null,
    },
    /**
     * Pending review of the selected gallery: the plan from the backend and
     * the choice made for every row. `null` when there is none.
     */
    review: null,
    /** Result of the one-shot edited-folder creation, shown inside the review. */
    editedResult: null,
    /** Visible tab of the selected gallery: "changes" or "history". */
    tab: "changes",
    /** Newer release found on GitHub: { latestVersion, currentVersion, url }. */
    update: null,
    /** The photographer said "Not now" to this version. */
    updateDismissed: null,
    /** Linked galleries that no longer exist in Picstome (this session). */
    goneGalleries: new Set(),
    /** Edited subfolders the last review found, by gallery id. */
    editedProposals: {},
};

const els = {
    envBadge: document.getElementById("envBadge"),
    btnAddGallery: document.getElementById("btnAddGallery"),
    galleryList: document.getElementById("galleryList"),
    btnHome: document.getElementById("btnHome"),
    mainActions: document.getElementById("mainActions"),
    home: document.getElementById("home"),
    homeSyncedSection: document.getElementById("homeSyncedSection"),
    homeSyncedTitle: document.getElementById("homeSyncedTitle"),
    homeSyncedHint: document.getElementById("homeSyncedHint"),
    homeSynced: document.getElementById("homeSynced"),
    homeRemoteSection: document.getElementById("homeRemoteSection"),
    homeRemoteTitle: document.getElementById("homeRemoteTitle"),
    homeRemoteHint: document.getElementById("homeRemoteHint"),
    homeRemote: document.getElementById("homeRemote"),
    homeRemoteStatus: document.getElementById("homeRemoteStatus"),
    homeEmpty: document.getElementById("homeEmpty"),
    homeEmptyTitle: document.getElementById("homeEmptyTitle"),
    homeEmptyHint: document.getElementById("homeEmptyHint"),
    gallerySearch: document.getElementById("gallerySearch"),
    searchEmpty: document.getElementById("searchEmpty"),
    syncEmpty: document.getElementById("syncEmpty"),
    emptyTitle: document.getElementById("emptyTitle"),
    emptyHint: document.getElementById("emptyHint"),
    btnDemo: document.getElementById("btnDemo"),

    accountChip: document.getElementById("accountChip"),
    accountInitial: document.getElementById("accountInitial"),
    accountName: document.getElementById("accountName"),
    accountEmail: document.getElementById("accountEmail"),
    btnConnect: document.getElementById("btnConnect"),
    accountMenu: document.getElementById("accountMenu"),
    accountCaret: document.getElementById("accountCaret"),
    btnOpenProfile: document.getElementById("btnOpenProfile"),
    btnCheckUpdates: document.getElementById("btnCheckUpdates"),
    updateStatus: document.getElementById("updateStatus"),
    btnConfirmAlt: document.getElementById("btnConfirmAlt"),
    detailRawMode: document.getElementById("detailRawMode"),
    reportRaw: document.getElementById("reportRaw"),
    btnLogout: document.getElementById("btnLogout"),
    btnInfo: document.getElementById("btnInfo"),

    detailName: document.getElementById("detailName"),
    titleLogo: document.getElementById("titleLogo"),
    btnOpenWebGallery: document.getElementById("btnOpenWebGallery"),
    detailPath: document.getElementById("detailPath"),
    detailPathText: document.getElementById("detailPathText"),
    pathRow: document.getElementById("pathRow"),
    btnGalleryMenu: document.getElementById("btnGalleryMenu"),
    galleryMenu: document.getElementById("galleryMenu"),
    btnMenuOpenFolder: document.getElementById("btnMenuOpenFolder"),
    btnMenuRaw: document.getElementById("btnMenuRaw"),
    notices: document.getElementById("notices"),
    galleryTabs: document.getElementById("galleryTabs"),
    tabChanges: document.getElementById("tabChanges"),
    tabHistory: document.getElementById("tabHistory"),
    historyCount: document.getElementById("historyCount"),
    homeAttentionSection: document.getElementById("homeAttentionSection"),
    homeAttentionTitle: document.getElementById("homeAttentionTitle"),
    homeAttention: document.getElementById("homeAttention"),
    accountDot: document.getElementById("accountDot"),
    btnUpdateApp: document.getElementById("btnUpdateApp"),
    toast: document.getElementById("toast"),
    sidebarResizer: document.getElementById("sidebarResizer"),
    activityPill: document.getElementById("activityPill"),
    activityText: document.getElementById("activityText"),
    activityFill: document.getElementById("activityFill"),
    detailStats: document.getElementById("detailStats"),
    detailLastSync: document.getElementById("detailLastSync"),
    btnSync: document.getElementById("btnSync"),
    btnFavoritesList: document.getElementById("btnFavoritesList"),
    btnChangeFolder: document.getElementById("btnChangeFolder"),
    btnUnlink: document.getElementById("btnUnlink"),

    idleState: document.getElementById("idleState"),
    idleTitle: document.getElementById("idleTitle"),
    idleHint: document.getElementById("idleHint"),
    btnIdleSync: document.getElementById("btnIdleSync"),
    welcome: document.getElementById("welcome"),
    welcomeTitle: document.getElementById("welcomeTitle"),
    welcomeHint: document.getElementById("welcomeHint"),
    btnConnectWelcome: document.getElementById("btnConnectWelcome"),
    btnDemoWelcome: document.getElementById("btnDemoWelcome"),

    progressWrap: document.getElementById("progressWrap"),
    progressTitle: document.getElementById("progressTitle"),
    progressPercent: document.getElementById("progressPercent"),
    progressBar: document.getElementById("progressBar"),
    progressFill: document.getElementById("progressFill"),
    progressText: document.getElementById("progressText"),
    progressSteps: document.getElementById("progressSteps"),
    progressHint: document.getElementById("progressHint"),
    reviewSteps: document.getElementById("reviewSteps"),
    reportSteps: document.getElementById("reportSteps"),

    review: document.getElementById("review"),
    reviewTitle: document.getElementById("reviewTitle"),
    reviewHint: document.getElementById("reviewHint"),
    btnReviewToggleAll: document.getElementById("btnReviewToggleAll"),
    reviewGroups: document.getElementById("reviewGroups"),
    reviewBar: document.getElementById("reviewBar"),
    reviewSummary: document.getElementById("reviewSummary"),
    btnReviewApply: document.getElementById("btnReviewApply"),
    btnReviewDiscard: document.getElementById("btnReviewDiscard"),
    report: document.getElementById("report"),
    reportIcon: document.getElementById("reportIcon"),
    reportIconUse: document.getElementById("reportIconUse"),
    reportSummary: document.getElementById("reportSummary"),
    reportTime: document.getElementById("reportTime"),
    reportCounts: document.getElementById("reportCounts"),
    reportFilesWrap: document.getElementById("reportFilesWrap"),
    reportFilesToggle: document.getElementById("reportFilesToggle"),
    reportFiles: document.getElementById("reportFiles"),
    reportIgnored: document.getElementById("reportIgnored"),
    reportIgnoredText: document.getElementById("reportIgnoredText"),
    btnIncludeIgnored: document.getElementById("btnIncludeIgnored"),
    history: document.getElementById("history"),
    historyEntries: document.getElementById("historyEntries"),
    btnClearLog: document.getElementById("btnClearLog"),

    infoModal: document.getElementById("infoModal"),
    infoTitle: document.getElementById("infoTitle"),
    infoVersionLabel: document.getElementById("infoVersionLabel"),
    infoAccountLabel: document.getElementById("infoAccountLabel"),
    infoVersion: document.getElementById("infoVersion"),
    infoAccount: document.getElementById("infoAccount"),
    btnInfoClose: document.getElementById("btnInfoClose"),
    btnTestMode: document.getElementById("btnTestMode"),
    testModeBox: document.getElementById("testModeBox"),
    menuLogoutSeparator: document.getElementById("menuLogoutSeparator"),
    testModeHint: document.getElementById("testModeHint"),

    ratingModal: document.getElementById("ratingModal"),
    ratingTitle: document.getElementById("ratingTitle"),
    ratingSubtitle: document.getElementById("ratingSubtitle"),
    ratingTarget: document.getElementById("ratingTarget"),
    btnRatingFolder: document.getElementById("btnRatingFolder"),
    ratingStars: document.getElementById("ratingStars"),
    ratingValue: document.getElementById("ratingValue"),
    ratingResult: document.getElementById("ratingResult"),
    btnRatingApply: document.getElementById("btnRatingApply"),
    btnRatingCancel: document.getElementById("btnRatingCancel"),
    btnRatingClose: document.getElementById("btnRatingClose"),
    starButtons: Array.from(document.querySelectorAll("#ratingStars .star-btn")),

    favoritesModal: document.getElementById("favoritesModal"),
    favoritesTitle: document.getElementById("favoritesTitle"),
    favoritesSubtitle: document.getElementById("favoritesSubtitle"),
    favoritesFilter: document.getElementById("favoritesFilter"),
    favoritesTabs: document.getElementById("favoritesTabs"),
    favoritesText: document.getElementById("favoritesText"),
    favoritesHint: document.getElementById("favoritesHint"),
    favoritesResult: document.getElementById("favoritesResult"),
    btnFavoritesClose: document.getElementById("btnFavoritesClose"),
    btnFavoritesCopy: document.getElementById("btnFavoritesCopy"),
    favoritesTabButtons: Array.from(
        document.querySelectorAll("#favoritesTabs .favorites-tab"),
    ),



    confirmModal: document.getElementById("confirmModal"),
    confirmTitle: document.getElementById("confirmTitle"),
    confirmMessage: document.getElementById("confirmMessage"),
    btnConfirmOk: document.getElementById("btnConfirmOk"),
    btnConfirmCancel: document.getElementById("btnConfirmCancel"),
};

for (const [key, el] of Object.entries(els)) {
    if (Array.isArray(el)) {
        if (el.length === 0) throw new Error(`Missing DOM element: ${key}`);
    } else if (!el) {
        throw new Error(`Missing DOM element: ${key}`);
    }
}

/* DOM helpers */

const SVG_NS = "http://www.w3.org/2000/svg";

/** Build an icon from the sprite in index.html (`#i-<name>`). */
function icon(name, className = "") {
    const svg = document.createElementNS(SVG_NS, "svg");
    svg.setAttribute("class", `icon ${className}`.trim());
    svg.setAttribute("aria-hidden", "true");
    const use = document.createElementNS(SVG_NS, "use");
    use.setAttribute("href", `#i-${name}`);
    svg.appendChild(use);
    return svg;
}

/**
 * Create an element with an optional class and text. Text always goes through
 * `textContent`, so filenames and server messages can never inject markup.
 */
function el(tag, className = "", text = null) {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text != null) node.textContent = String(text);
    return node;
}

/**
 * Set the visible text of a button that also carries an icon. Buttons built
 * as `<svg/><span class="label">` keep their icon; plain buttons get text.
 */
function setLabel(button, text) {
    const label = button.querySelector(":scope > .label");
    (label || button).textContent = text;
}

/** Tooltip and accessible name of an icon-only button. */
function setTooltip(button, text) {
    button.title = text;
    button.setAttribute("aria-label", text);
}

/**
 * Fill `{name}` placeholders. `{n:photo|photos}` picks the singular or the
 * plural form from the value of `n`, so texts never show "photo(s)".
 */
function fmt(template, vars = {}) {
    return String(template || "").replace(
        /\{(\w+)(?::([^|{}]*)\|([^{}]*))?\}/g,
        (match, key, one, many) => {
            if (!(key in vars)) return match;
            if (one === undefined) return String(vars[key]);
            return Number(vars[key]) === 1 ? one : many;
        },
    );
}

function normalizeRating(value) {
    const v = String(value ?? "").trim();
    return ["1", "2", "3", "4", "5"].includes(v) ? v : "1";
}

function stem(filename) {
    return String(filename || "").replace(/\.[^.]+$/, "");
}

function show(el) {
    el.classList.remove("hidden");
}

function hide(el) {
    el.classList.add("hidden");
}

async function copyText(text) {
    if (!text) return false;
    try {
        if (navigator.clipboard?.writeText) {
            await navigator.clipboard.writeText(text);
            return true;
        }
    } catch {
        // Fall through to the legacy textarea copy.
    }
    try {
        const helper = document.createElement("textarea");
        helper.value = text;
        helper.setAttribute("readonly", "");
        helper.style.position = "fixed";
        helper.style.opacity = "0";
        document.body.appendChild(helper);
        helper.select();
        const copied = document.execCommand("copy");
        document.body.removeChild(helper);
        return copied;
    } catch {
        return false;
    }
}

function warningText(warning) {
    const s = state.strings;
    const vars = {
        filename: warning.filename || "—",
        preferred: warning.preferred || "—",
    };
    if (warning.kind === "duplicate_local_ignored" && s?.duplicateLocalIgnored) {
        return fmt(s.duplicateLocalIgnored, vars);
    }
    if (warning.kind === "file_too_large" && s?.fileTooLarge) {
        return fmt(s.fileTooLarge, vars);
    }
    if (warning.kind === "unsafe_filename" && s?.unsafeFilename) {
        return fmt(s.unsafeFilename, vars);
    }
    if (warning.kind === "edited_folder_unsupported" && s?.editedFolderUnsupported) {
        return s.editedFolderUnsupported;
    }
    if (warning.kind === "edited_folder_lookup_failed" && s?.editedFolderLookupFailed) {
        return s.editedFolderLookupFailed;
    }
    return warning.message || "";
}

function syncErrorReport(err, galleryId = state.currentGalleryId) {
    return {
        galleryId,
        counts: {},
        downloaded: [],
        uploaded: [],
        conflicts: [],
        errors: [{ filename: "—", message: err?.message || String(err) }],
        proposals: { deleteRemote: [] },
        favorites: [],
    };
}

/**
 * The header's primary button is always the gallery's next step: "Review
 * changes", or "Locate folder…" when its folder is gone.
 */
function renderSyncButton(s) {
    const gallery = currentGallery();
    const missing = gallery && !gallery.exists;
    const busyHere = state.syncBusy && state.syncTarget?.galleryId === gallery?.galleryId;
    const busyLabel = state.syncTarget?.mode === "review" ? s.reviewing : s.applyingShort;
    setLabel(els.btnSync, busyHere ? busyLabel : missing ? s.actionLocate : s.review);
    els.btnSync.querySelector("use")?.setAttribute("href", missing ? "#i-folder" : "#i-sync");
    els.btnSync.classList.toggle("busy", busyHere);
}

function formatBytes(bytes) {
    const value = Number(bytes) || 0;
    if (value < 1024) return `${value} B`;
    const units = ["KB", "MB", "GB", "TB", "PB"];
    let amount = value;
    let index = -1;
    do {
        amount /= 1024;
        index += 1;
    } while (amount >= 1024 && index < units.length - 1);
    return `${amount.toFixed(amount >= 10 ? 0 : 1)} ${units[index]}`;
}

function galleryStatsText(gallery) {
    return fmt(state.strings?.galleryStats || "{n} · {size}", {
        n: Number(gallery.photoCount) || 0,
        size: formatBytes(gallery.localBytes),
    });
}

function formatDateShort(value) {
    if (!value) return state.strings?.never || "never";
    try {
        return new Date(value).toLocaleDateString(
            state.lang === "es" ? "es-ES" : "en-US",
            { month: "short", day: "numeric" },
        );
    } catch {
        return String(value);
    }
}

function formatDate(value) {
    if (!value) return state.strings?.never || "never";
    try {
        return new Date(value).toLocaleString(state.lang === "es" ? "es-ES" : "en-US", {
            dateStyle: "medium",
            timeStyle: "short",
        });
    } catch {
        return String(value);
    }
}

/** Camera RAW formats (DNG included), as in the sync engine. */
const RAW_EXTENSIONS = new Set([
    "dng", "cr3", "cr2", "arw", "nef", "raf", "orf", "rw2", "pef", "srw", "mos", "mrw", "3fr",
]);

function isRawFile(filename) {
    const ext = String(filename || "").split(".").pop().toLowerCase();
    return RAW_EXTENSIONS.has(ext);
}

/** First letter of a name for avatars, `?` when there is none. */
function initial(name) {
    return String(name || "").trim().charAt(0).toUpperCase() || "?";
}

function currentGallery() {
    return state.galleries.find(
        (gallery) => gallery.galleryId === state.currentGalleryId,
    );
}

function applyStrings() {
    const s = state.strings;
    if (!s) return;

    setTooltip(els.btnHome, s.home);
    els.gallerySearch.placeholder = s.searchGalleries;
    els.btnAddGallery.title = s.createGallery;
    els.btnAddGallery.setAttribute("aria-label", s.createGallery);
    els.searchEmpty.textContent = s.noSearchResults;
    els.emptyTitle.textContent = s.noGalleries;
    els.emptyHint.textContent = s.noGalleriesHint;
    els.btnDemo.textContent = s.syncDemo;
    els.btnConnect.textContent = s.connect;
    els.btnConnectWelcome.textContent = s.connect;
    els.btnDemoWelcome.textContent = s.syncDemo;
    setLabel(els.btnLogout, s.logout);
    setLabel(els.btnOpenProfile, s.myProfile);
    setLabel(els.btnCheckUpdates, s.checkUpdates);
    setLabel(els.btnInfo, s.info);
    renderSyncButton(s);
    setLabel(els.btnChangeFolder, s.changeFolder);
    els.btnChangeFolder.title = s.changeFolder;
    setLabel(els.btnUnlink, s.actionUnlink);
    setLabel(els.btnMenuOpenFolder, s.openFolder);
    setTooltip(els.btnGalleryMenu, s.galleryMenu);
    els.tabChanges.textContent = s.tabChanges;
    setLabel(els.tabHistory, s.tabHistory);
    els.homeAttentionTitle.textContent = s.attentionTitle;
    setTooltip(els.activityPill, s.activityGoTo);
    els.sidebarResizer.title = s.resizeSidebar;
    els.sidebarResizer.setAttribute("aria-label", s.resizeSidebar);
    els.detailPath.title = s.openFolder;
    els.btnOpenWebGallery.title = s.openGalleryInPicstome;
    els.btnOpenWebGallery.setAttribute("aria-label", s.openGalleryInPicstome);

    els.infoTitle.textContent = s.infoTitle;
    els.infoVersionLabel.textContent = s.infoVersion;
    els.infoAccountLabel.textContent = s.infoAccount;
    els.btnInfoClose.textContent = s.infoClose;

    setLabel(els.btnFavoritesList, s.favoritesList);
    els.favoritesTitle.textContent = s.favoritesListTitle;
    els.favoritesFilter.placeholder = s.favoritesListSearch;
    els.btnFavoritesClose.textContent = s.infoClose;
    els.btnFavoritesCopy.textContent = s.favoritesListCopy;
    const favoritesTabs = {
        lightroom: s.favoritesTabLightroom,
        captureone: s.favoritesTabCaptureOne,
        finder: s.favoritesTabFinder,
        list: s.favoritesTabList,
    };
    for (const button of els.favoritesTabButtons) {
        button.textContent = favoritesTabs[button.dataset.tab] || "";
    }
    els.btnRatingApply.textContent = s.applyRating;
    els.btnRatingCancel.textContent = s.notNow;
    els.btnRatingClose.textContent = s.infoClose;
    els.btnRatingFolder.textContent = s.chooseFolder;
    els.btnClearLog.textContent = s.clearLog;
    els.btnConfirmCancel.textContent = s.cancel;
    for (const button of els.starButtons) {
        const n = Number(button.dataset.rating);
        button.setAttribute("aria-label", fmt(s.starsLabel || "{n}", { n }));
    }
}

function renderAccount() {
    const s = state.strings;
    if (!s) return;

    const connected = Boolean(state.auth.connected);
    const name = state.auth.name || state.auth.email || "";
    els.accountName.textContent = connected ? name || s.connectedAs : s.notConnected;
    els.accountEmail.textContent = connected ? state.auth.email || "" : "";
    // Only a real profile photo is shown: a letter tile added nothing next
    // to the name, so without a photo the avatar is left out entirely.
    els.accountInitial.replaceChildren();
    if (connected && state.avatar) {
        const img = el("img", "gallery-cover");
        img.src = state.avatar;
        img.alt = "";
        els.accountInitial.appendChild(img);
    }
    els.accountInitial.classList.toggle("hidden", !(connected && state.avatar));
    // The menu is always available (Info lives there); profile and log out
    // only make sense with a session.
    els.btnOpenProfile.classList.toggle("hidden", !connected);
    els.menuLogoutSeparator.classList.toggle("hidden", !connected);

    els.btnConnect.classList.toggle("hidden", connected);
    els.btnLogout.classList.toggle("hidden", !connected);
    els.btnConnectWelcome.classList.toggle("hidden", connected);
    els.btnDemo.classList.toggle("hidden", !state.mock);
    els.btnDemoWelcome.classList.toggle("hidden", !state.mock);
}

function renderRuntimeInfo() {
    const s = state.strings;
    if (!s) return;
    const config = state.config || {};
    const kind = config.apiKind || "custom";
    const badge =
        kind === "development"
            ? "DEV"
            : kind === "local"
              ? "LOCAL"
              : kind === "demo"
                ? "DEMO"
                : kind === "custom"
                  ? "CUSTOM"
                  : "";
    const showBadge = kind !== "production" && Boolean(badge);

    els.envBadge.textContent = badge;
    els.envBadge.classList.toggle("hidden", !showBadge);
    els.envBadge.title = showBadge ? `${badge} API` : "";

    // The build profile only matters when it is not a normal release.
    const profile = config.buildProfile && config.buildProfile !== "release"
        ? ` (${config.buildProfile})`
        : "";
    els.infoVersion.textContent = `${config.appVersion || "?"}${profile}`;
    els.infoAccount.textContent = state.auth.connected
        ? [state.auth.name, state.auth.email].filter(Boolean).join(" · ")
        : "—";
    const testMode = kind === "development";
    // Test mode is hidden: it is entered with three quick clicks on the
    // version number and only shows up here while it is active.
    els.testModeBox.classList.toggle("hidden", !testMode);
    els.btnTestMode.textContent = s.testModeActive;
    els.testModeHint.textContent = s.testModeActiveHint;
}

function filteredGalleries() {
    const query = state.galleryQuery.trim().toLowerCase();
    if (!query) return state.galleries;
    return state.galleries.filter(
        (gallery) =>
            gallery.name.toLowerCase().includes(query) ||
            gallery.localPath.toLowerCase().includes(query),
    );
}

/* Ordering
 *
 * Linked galleries: most recently synced first, never-synced ones last. Picstome galleries: newest created first.
 * Picstome sorts its list by *last modification*, which put old galleries
 * that were touched recently above new ones; gallery ids are ULIDs, whose
 * first ten characters encode the creation time, so the order is derived
 * from the id and needs no server change.
 */

const ULID_ALPHABET = "0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/** Creation time (ms) encoded in a ULID, or null for other ids. */
function ulidTime(id) {
    const value = String(id || "").toUpperCase();
    if (!/^[0-9A-HJKMNP-TV-Z]{26}$/.test(value)) return null;
    let time = 0;
    for (const char of value.slice(0, 10)) {
        time = time * 32 + ULID_ALPHABET.indexOf(char);
    }
    return time;
}

/** Best available creation time of a Picstome gallery summary. */
function createdAt(gallery) {
    return ulidTime(gallery.id) ?? (Date.parse(gallery.updatedAt || gallery.updated_at) || 0);
}

function byNewestCreated(a, b) {
    return createdAt(b) - createdAt(a);
}

/** Most recently synced first; never-synced galleries last. */
function byLastSync(a, b) {
    return (b.lastSyncAt || 0) - (a.lastSyncAt || 0);
}

/** Linked galleries listed before the "Show all" toggle. */
const LINKED_PREVIEW = 12;

/** Linked galleries in sidebar/home order. */
function sortedGalleries(galleries = state.galleries) {
    return [...galleries].sort(byLastSync);
}

/** Unlinked Picstome galleries, newest first. */
function recentGalleryItems(limit = 5) {
    const linked = new Set(state.galleries.map((gallery) => gallery.galleryId));
    const seen = new Set();
    return state.recentGalleries.items
        .filter((gallery) => {
            if (linked.has(gallery.id) || seen.has(gallery.id)) return false;
            seen.add(gallery.id);
            return true;
        })
        .sort(byNewestCreated)
        .slice(0, limit);
}

/** Load the photographer's profile photo once per signed-in account. */
async function loadAvatar() {
    const key = state.auth.email || state.auth.name || "";
    if (state.avatarFor === key) return;
    state.avatarFor = key;
    try {
        state.avatar = (await invoke("get_account_avatar")) || null;
    } catch {
        state.avatar = null;
    }
    renderAccount();
}

/* Covers */

/** Thumbnail tile for a gallery: its cover when known, else its initial. */
function galleryAvatar(gallery, className = "gallery-avatar") {
    const avatar = el("span", className);
    const cover = state.covers[gallery.galleryId];
    if (cover) {
        const img = el("img", "gallery-cover");
        img.src = cover;
        img.alt = "";
        img.decoding = "async";
        avatar.classList.add("has-cover");
        avatar.appendChild(img);
    } else {
        avatar.textContent = initial(gallery.name);
    }
    return avatar;
}

/** Tile for a Picstome gallery that is not on this computer. */
function remoteAvatar(className = "gallery-avatar") {
    const avatar = el("span", `${className} remote-gallery-avatar`);
    avatar.appendChild(icon("cloud-off"));
    return avatar;
}

/**
 * Load cover thumbnails for the linked galleries. Runs when the set of
 * linked galleries changes or after a sync (`force`); covers are cached on
 * disk by the backend, so this is cheap after the first time.
 */
async function loadCovers(force = false) {
    const key = state.galleries
        .map((gallery) => gallery.galleryId)
        .sort()
        .join(",");
    if (!key || (!force && key === state.coversKey)) return;
    state.coversKey = key;
    try {
        state.covers = (await invoke("get_gallery_covers")) || {};
        renderGalleryList();
        renderHome();
    } catch {
        // Covers are decoration; initials remain when they cannot load.
    }
}

function resetRecentGalleries() {
    state.recentGalleries.loadedFor = null;
    state.recentGalleries.items = [];
    state.recentGalleries.loading = false;
    state.recentGalleries.error = null;
}

async function loadRecentGalleries() {
    const key = state.config.apiBase;
    if (!state.auth.connected || state.recentGalleries.loading) return;
    if (state.recentGalleries.loadedFor === key) return;
    const recent = state.recentGalleries;
    recent.loading = true;
    recent.error = null;
    renderGalleryList();
    try {
        const result = await invoke("search_remote_galleries", {
            search: "",
            page: 1,
            // Picstome orders by last modification; fetch a wider window so
            // the newest *created* galleries are in it once sorted locally.
            perPage: 50,
        });
        if (!state.auth.connected || key !== state.config.apiBase) return;
        recent.items = Array.isArray(result.data) ? result.data : [];
        recent.loadedFor = key;
    } catch (err) {
        recent.error = err?.message || String(err);
        recent.loadedFor = key;
    } finally {
        recent.loading = false;
        renderGalleryList();
        renderHome();
    }
}

function maybeLoadRecentGalleries() {
    if (!state.auth.connected) {
        resetRecentGalleries();
        return;
    }
    loadRecentGalleries();
}

function remoteGalleryRow(gallery, s) {
    const row = el("button", "gallery-row remote-gallery-row");
    row.type = "button";
    row.dataset.remote = "1";
    row.dataset.galleryId = gallery.id;
    row.dataset.galleryName = gallery.name || "Gallery";
    row.title = `${gallery.name || "Gallery"}\n${s.remoteGalleryHint}`;

    const avatar = remoteAvatar();
    const info = el("span", "gallery-info");
    info.append(
        el("span", "gallery-name", gallery.name || "Gallery"),
        el("span", "gallery-meta", remoteGalleryMeta(gallery, s)),
    );
    row.append(avatar, info);
    return row;
}

function renderRecentGallerySection(s) {
    if (remoteSearchQuery()) return;
    const recent = state.recentGalleries;
    const items = recentGalleryItems();
    if (
        !state.auth.connected ||
        (items.length === 0 && !recent.loading && !recent.error)
    ) {
        return;
    }

    const section = remoteSection("recent-gallery-section", s.recentGalleries, null);
    for (const gallery of items) {
        section.appendChild(remoteGalleryRow(gallery, s));
    }
    const status = remoteStatus(recent, s);
    if (status) section.appendChild(status);
    els.galleryList.appendChild(section);
}

/** "Not synced · Created 12 Nov" for a Picstome gallery row. */
function remoteGalleryMeta(gallery, s) {
    const created = createdAt(gallery);
    return created
        ? `${s.notSynced} · ${fmt(s.createdOn, { date: formatDateShort(created) })}`
        : s.notSynced;
}

/** A sidebar section listing Picstome galleries that are not linked yet. */
function remoteSection(extraClass, title, count) {
    const section = el("div", `remote-gallery-section ${extraClass}`.trim());
    const head = el("div", "remote-gallery-head");
    head.appendChild(el("span", "", title));
    if (count != null) head.appendChild(el("span", "remote-gallery-count", count));
    section.appendChild(head);
    return section;
}

/** Loading / error line shared by the recent and search sections. */
function remoteStatus(source, s) {
    if (source.loading) return el("div", "remote-gallery-status", s.remoteSearching);
    if (source.error) {
        return el(
            "div",
            "remote-gallery-status error",
            `${s.remoteSearchError}: ${source.error}`,
        );
    }
    return null;
}

function remoteSearchQuery() {
    const query = state.galleryQuery.trim();
    return state.auth.connected && query.length >= 2 ? query : "";
}

function remoteGalleries() {
    const linked = new Set(state.galleries.map((gallery) => gallery.galleryId));
    const seen = new Set();
    return state.remoteGalleries.items.filter((gallery) => {
        if (linked.has(gallery.id) || seen.has(gallery.id)) return false;
        seen.add(gallery.id);
        return true;
    });
}

let remoteSearchTimer = null;

function clearRemoteSearch() {
    if (remoteSearchTimer) {
        clearTimeout(remoteSearchTimer);
        remoteSearchTimer = null;
    }
    state.remoteGalleries.requestId += 1;
    state.remoteGalleries.page = 0;
    state.remoteGalleries.items = [];
    state.remoteGalleries.meta = null;
    state.remoteGalleries.loading = false;
    state.remoteGalleries.error = null;
}

function scheduleRemoteSearch() {
    if (remoteSearchTimer) clearTimeout(remoteSearchTimer);
    if (!remoteSearchQuery()) {
        clearRemoteSearch();
        renderGalleryList();
        return;
    }
    state.remoteGalleries.loading = true;
    state.remoteGalleries.error = null;
    renderGalleryList();
    remoteSearchTimer = setTimeout(() => {
        remoteSearchTimer = null;
        searchRemoteGalleries(1, true);
    }, 320);
}

async function searchRemoteGalleries(page, replace) {
    const query = remoteSearchQuery();
    if (!query) return;
    const remote = state.remoteGalleries;
    const requestId = ++remote.requestId;
    if (replace) {
        remote.items = [];
        remote.meta = null;
        remote.page = 0;
    }
    remote.loading = true;
    remote.error = null;
    renderGalleryList();

    try {
        const result = await invoke("search_remote_galleries", {
            search: query,
            page,
            perPage: remote.perPage,
        });
        if (requestId !== remote.requestId || query !== remoteSearchQuery()) {
            return;
        }
        const existing = new Set(remote.items.map((gallery) => gallery.id));
        const incoming = Array.isArray(result.data) ? result.data : [];
        remote.items = replace
            ? incoming
            : [
                  ...remote.items,
                  ...incoming.filter((gallery) => !existing.has(gallery.id)),
              ];
        remote.meta = result.meta || null;
        remote.page = result.meta?.currentPage || page;
    } catch (err) {
        if (requestId !== remote.requestId) return;
        remote.error = err?.message || String(err);
    } finally {
        if (requestId === remote.requestId) {
            remote.loading = false;
            renderGalleryList();
        }
    }
}

function renderRemoteGallerySection(s) {
    if (!remoteSearchQuery()) return;
    const remote = state.remoteGalleries;
    const items = remoteGalleries();
    if (items.length === 0 && !remote.loading && !remote.error) return;

    const section = remoteSection(
        "",
        s.remoteResults,
        remote.meta?.total != null ? String(remote.meta.total) : "",
    );
    for (const gallery of items) {
        section.appendChild(remoteGalleryRow(gallery, s));
    }
    const status = remoteStatus(remote, s);
    if (status) {
        section.appendChild(status);
    } else if (remote.meta && remote.meta.currentPage < remote.meta.lastPage) {
        const more = el("button", "remote-more", s.remoteLoadMore);
        more.type = "button";
        more.dataset.page = String(remote.meta.currentPage + 1);
        section.appendChild(more);
    }

    els.galleryList.appendChild(section);
}

function renderGalleryList() {
    const s = state.strings;
    if (!s) return;
    els.galleryList.replaceChildren();
    const searchingRemote = Boolean(remoteSearchQuery());
    const recentVisible =
        !searchingRemote &&
        state.auth.connected &&
        (state.recentGalleries.loading ||
            Boolean(state.recentGalleries.error) ||
            recentGalleryItems().length > 0);
    els.syncEmpty.classList.toggle(
        "hidden",
        state.galleries.length > 0 || searchingRemote || recentVisible,
    );
    const galleries = filteredGalleries();
    const remote = state.remoteGalleries;
    const remoteHasResults =
        searchingRemote &&
        (remote.loading ||
            Boolean(remote.error) ||
            remoteGalleries().length > 0);
    els.searchEmpty.classList.toggle(
        "hidden",
        state.galleries.length === 0 ||
            galleries.length > 0 ||
            remoteHasResults,
    );

    els.btnHome.classList.toggle("selected", !state.currentGalleryId);
    if (galleries.length > 0) {
        const head = el("div", "remote-gallery-head local-gallery-head");
        head.append(
            el("span", "", s.onThisComputer),
            el("span", "remote-gallery-count", String(galleries.length)),
        );
        els.galleryList.appendChild(head);
    }

    // With dozens or hundreds of linked galleries the list would push
    // "Recent in Picstome" out of sight: show the most recent ones and a
    // toggle. A search always lists every match.
    const ordered = sortedGalleries(galleries);
    const collapsible = !state.galleryQuery.trim() && ordered.length > LINKED_PREVIEW;
    const visible =
        collapsible && !state.showAllLinked ? ordered.slice(0, LINKED_PREVIEW) : ordered;
    for (const gallery of visible) {
        const row = el("button", "gallery-row");
        row.type = "button";
        row.dataset.galleryId = gallery.galleryId;
        // Long names are cut with "…": the tooltip shows the whole name.
        row.title = `${gallery.name}\n${gallery.exists ? gallery.localPath : s.folderMissing}`;
        row.classList.toggle("selected", gallery.galleryId === state.currentGalleryId);
        row.setAttribute(
            "aria-current",
            gallery.galleryId === state.currentGalleryId ? "true" : "false",
        );

        const info = el("span", "gallery-info");
        info.append(
            el("span", "gallery-name", gallery.name),
            el("span", "gallery-stats", galleryStatsText(gallery)),
            gallery.exists
                ? el(
                      "span",
                      "gallery-meta",
                      `${s.lastSync}: ${formatDateShort(gallery.lastSyncAt)}`,
                  )
                : el("span", "gallery-meta warn", s.folderMissing),
        );
        const avatar = galleryAvatar(gallery);
        const tone = galleryTone(gallery);
        if (tone) avatar.appendChild(el("span", `status-dot ${tone}`));
        if (state.syncBusy && state.syncTarget?.galleryId === gallery.galleryId) {
            avatar.appendChild(el("span", "status-dot busy"));
        }
        row.append(avatar, info);
        els.galleryList.appendChild(row);
    }
    if (collapsible) {
        const toggle = el(
            "button",
            "list-toggle",
            state.showAllLinked ? s.showFewer : fmt(s.showAll, { n: ordered.length }),
        );
        toggle.type = "button";
        toggle.dataset.toggle = "linked";
        els.galleryList.appendChild(toggle);
    }

    renderRecentGallerySection(s);
    renderRemoteGallerySection(s);
}

/** One card on the home page. */
function homeCard({ avatar, title, lines, dataset }) {
    const card = el("button", "home-card");
    card.type = "button";
    card.title = title;
    Object.assign(card.dataset, dataset);
    const info = el("span", "home-card-info");
    info.appendChild(el("span", "home-card-title", title));
    for (const [text, cls] of lines) info.appendChild(el("span", cls, text));
    card.append(avatar, info);
    return card;
}

/**
 * Home page: recently synced galleries with their covers, then the newest
 * Picstome galleries that are not on this computer yet.
 */
function renderHome() {
    const s = state.strings;
    if (!s || els.home.classList.contains("hidden")) return;

    els.homeSyncedTitle.textContent = s.homeSyncedTitle;
    els.homeSyncedHint.textContent = s.homeSyncedHint;
    els.homeRemoteTitle.textContent = s.homeRemoteTitle;
    els.homeRemoteHint.textContent = s.homeRemoteHint;
    els.homeEmptyTitle.textContent = s.homeEmptyTitle;
    els.homeEmptyHint.textContent = s.homeEmptyHint;

    const attention = homeNotices(s);
    els.homeAttention.replaceChildren(...attention.map(noticeView));
    els.homeAttentionSection.classList.toggle("hidden", attention.length === 0);

    const synced = sortedGalleries().slice(0, 6);
    els.homeSynced.replaceChildren(
        ...synced.map((gallery) =>
            homeCard({
                avatar: galleryAvatar(gallery, "home-card-cover"),
                title: gallery.name,
                lines: [
                    [galleryStatsText(gallery), "home-card-meta"],
                    gallery.exists
                        ? [`${s.lastSync}: ${formatDateShort(gallery.lastSyncAt)}`, "home-card-meta"]
                        : [s.folderMissing, "home-card-meta warn"],
                ],
                dataset: { galleryId: gallery.galleryId },
            }),
        ),
    );
    els.homeSyncedSection.classList.toggle("hidden", synced.length === 0);

    const recent = state.recentGalleries;
    const remote = state.auth.connected ? recentGalleryItems(6) : [];
    els.homeRemote.replaceChildren(
        ...remote.map((gallery) =>
            homeCard({
                avatar: remoteAvatar("home-card-cover"),
                title: gallery.name || "Gallery",
                lines: [
                    [remoteGalleryMeta(gallery, s), "home-card-meta"],
                    [s.syncGalleryAction, "home-card-action"],
                ],
                dataset: {
                    remote: "1",
                    galleryId: gallery.id,
                    galleryName: gallery.name || "Gallery",
                },
            }),
        ),
    );
    const status = remoteStatus(recent, s);
    els.homeRemoteStatus.textContent = status ? status.textContent : "";
    els.homeRemoteStatus.classList.toggle("hidden", !status);
    const remoteVisible = state.auth.connected && (remote.length > 0 || Boolean(status));
    els.homeRemoteSection.classList.toggle("hidden", !remoteVisible);
    els.homeEmpty.classList.toggle(
        "hidden",
        synced.length > 0 || remoteVisible || attention.length > 0,
    );
}

/** Leave the selected gallery and show the home page. */
function goHome() {
    const applying = state.syncBusy && state.syncTarget?.galleryId === state.review?.galleryId;
    if (state.review && !applying) discardReview();
    closeGalleryMenu();
    state.currentGalleryId = null;
    state.report = null;
    renderAll();
    refreshLog();
}

function renderMain() {
    const s = state.strings;
    if (!s) return;
    const gallery = currentGallery();

    els.mainActions.classList.toggle("hidden", !gallery);
    if (!gallery) {
        state.currentGalleryId = null;
        hide(els.progressWrap);
        hide(els.report);
        hide(els.idleState);
        const homeVisible = state.auth.connected || state.galleries.length > 0;
        els.welcome.classList.toggle("hidden", homeVisible);
        els.home.classList.toggle("hidden", !homeVisible);
        renderHome();
        // Home is the app's front page: it carries the app's own name and
        // logo (the sidebar no longer repeats them).
        els.detailName.textContent = s.appTitle;
        els.detailName.title = "";
        show(els.titleLogo);
        els.btnOpenWebGallery.classList.add("hidden");
        els.detailPathText.textContent = s.syncHint;
        els.detailPath.disabled = true;
        els.detailPath.classList.add("hidden");
        els.detailPath.classList.remove("warn");
        els.pathRow.classList.add("hidden");
        hide(els.galleryTabs);
        hide(els.notices);
        hide(els.history);
        closeGalleryMenu();
        els.detailStats.textContent = "";
        els.detailLastSync.textContent = "";
        // The RAW setting belongs to a gallery: none on the home page.
        els.detailRawMode.classList.add("hidden");
        els.welcomeTitle.textContent = s.noGalleryTitle;
        els.welcomeHint.textContent = s.noGalleryHint;
        els.btnSync.disabled = true;
        els.btnFavoritesList.disabled = true;
        return;
    }

    hide(els.welcome);
    hide(els.home);
    hide(els.titleLogo);
    const onChanges = state.tab === "changes";
    const reviewing = state.review?.galleryId === gallery.galleryId;
    const busyHere = state.syncBusy && state.syncTarget?.galleryId === gallery.galleryId;
    const busyElsewhere = state.syncBusy && !busyHere;
    const reportHere = Boolean(state.report) && reportGalleryId(state.report) === gallery.galleryId;
    // A missing folder is explained by its notice; there is nothing to review.
    const showIdle =
        onChanges && gallery.exists && !busyHere && !reportHere && !reviewing;
    els.idleState.classList.toggle("hidden", !showIdle);
    els.idleTitle.textContent = s.readyToReview;
    els.idleHint.textContent = busyElsewhere
        ? fmt(s.busyElsewhere, { name: state.syncTarget?.name || "" })
        : s.reviewIdleHint;
    els.btnIdleSync.textContent = s.review;
    els.btnIdleSync.disabled = state.syncBusy;
    els.idleState.classList.remove("warn");
    els.idleState.querySelector(".idle-icon use")?.setAttribute("href", "#i-sync");

    const notices = galleryNotices(gallery, s);
    els.notices.replaceChildren(...notices.map(noticeView));
    els.notices.classList.toggle("hidden", notices.length === 0);
    show(els.galleryTabs);
    els.tabChanges.classList.toggle("active", onChanges);
    els.tabHistory.classList.toggle("active", !onChanges);
    els.tabChanges.setAttribute("aria-selected", String(onChanges));
    els.tabHistory.setAttribute("aria-selected", String(!onChanges));
    els.detailName.textContent = gallery.name;
    els.detailName.title = gallery.name;
    els.btnOpenWebGallery.classList.remove("hidden");
    els.btnOpenWebGallery.title = s.openGalleryInPicstome;
    els.btnOpenWebGallery.setAttribute("aria-label", s.openGalleryInPicstome);
    els.pathRow.classList.remove("hidden");
    els.detailPath.classList.remove("hidden");
    els.detailPathText.textContent = gallery.exists ? gallery.localPath : s.folderMissing;
    els.detailPath.classList.toggle("warn", !gallery.exists);
    els.detailPath.disabled = !gallery.exists;
    els.detailPath.title = gallery.exists ? s.openFolder : s.folderMissing;
    els.detailStats.textContent = galleryStatsText(gallery);
    const rawLabels = { jpeg_only: s.rawModeJpegOnly, jpeg_and_raw: s.rawModeJpegAndRaw };
    els.detailRawMode.replaceChildren();
    if (gallery.rawMode) {
        const label = `${rawLabels[gallery.rawMode]} · ${s.rawModeChange}`;
        els.detailRawMode.append(icon("pencil"), el("span", "", label));
        els.detailRawMode.setAttribute("aria-label", label);
    }
    els.detailRawMode.title = s.rawChangeTitle;
    els.detailRawMode.classList.toggle("hidden", !gallery.rawMode);
    els.detailLastSync.textContent = fmt(s.lastSyncAt, {
        date: formatDate(gallery.lastSyncAt),
    });
    els.btnSync.disabled = state.syncBusy;
    renderSyncButton(s);
    // Folder changes and unlinking rewrite the gallery state the running
    // sync is using; the backend refuses them too, so do not offer them.
    els.btnFavoritesList.disabled = false;
    els.btnChangeFolder.disabled = state.syncBusy;
    els.btnUnlink.disabled = state.syncBusy;
    els.btnMenuOpenFolder.disabled = !gallery.exists;
    setLabel(els.btnMenuRaw, rawLabels[gallery.rawMode] || s.rawModeJpegOnly);
    els.btnMenuRaw.classList.toggle("hidden", !gallery.rawMode);
    els.btnMenuRaw.disabled = state.syncBusy;
}

function syncProgressView(progress, s) {
    let title = s.checkingChanges;
    let ratio = null;
    let detail = "";

    if (progress.phase === "scan" || progress.phase === "scanning") {
        title = s.scanningLocal;
        // The walk reports how many entries it has seen; the total is unknown
        // until it finishes, so the bar stays indeterminate but the counter
        // proves the app is working.
        const seen = progress.fileDone || 0;
        const matched = progress.done || 0;
        detail = seen > 0
            ? fmt(s.scanSeenEntries, { seen, matched })
            : "";
    } else if (progress.phase === "hash") {
        title = fmt(s.hashingLocal, {
            done: progress.done || 0,
            total: progress.total || 0,
        });
        if (progress.total) {
            ratio = Math.min(1, (progress.done || 0) / progress.total);
        }
    } else if (progress.phase === "download" || progress.phase === "upload") {
        title = fmt(
            progress.phase === "download" ? s.downloadingProgress : s.uploadingProgress,
            { done: progress.done || 0, total: progress.total || 0 },
        );
        ratio = transferRatio(progress);
        detail = transferDetail(progress);
    } else if (progress.phase === "done") {
        title = s.progressDone;
        ratio = 1;
    }
    return { title, ratio, detail };
}

/**
 * Fraction of a transfer phase that is complete. Bytes across all concurrent
 * files give a smooth bar; the file count is the fallback when a size is
 * unknown.
 */
function transferRatio(progress) {
    if (progress.bytesTotal) {
        return Math.min(1, (progress.bytesDone || 0) / progress.bytesTotal);
    }
    if (progress.total) {
        return Math.min(1, (progress.done || 0) / progress.total);
    }
    return null;
}

/** "IMG_0001.CR3 · 12 MB / 48 MB" for the file currently moving. */
function transferDetail(progress) {
    const file = progress.file || "";
    const parallel = Array.isArray(progress.active) ? progress.active.length : 0;
    const bytes = progress.bytesTotal
        ? `${formatBytes(progress.bytesDone)} / ${formatBytes(progress.bytesTotal)}`
        : "";
    if (parallel > 1 && state.strings?.transferParallel) {
        const atOnce = fmt(state.strings.transferParallel, { n: parallel });
        return [atOnce, bytes, file].filter(Boolean).join(" · ");
    }
    if (bytes) {
        return `${file} · ${bytes}`;
    }
    return file;
}

/** Apply a progress view to a bar fill and its percentage label. */
function paintBar(fill, percent, ratio) {
    if (typeof ratio === "number") {
        fill.style.width = `${Math.max(2, ratio * 100)}%`;
        percent.textContent = `${Math.round(ratio * 100)}%`;
    } else {
        fill.style.width = "";
        percent.textContent = "";
    }
}

/**
 * Review → Choose → Apply → Done, the four steps of every sync. `current` is
 * the index of the step in progress; 4 marks them all done.
 */
function renderSteps(container, current) {
    const s = state.strings;
    const labels = [s.stepReview, s.stepChoose, s.stepApply, s.stepDone];
    container.replaceChildren(
        ...labels.flatMap((label, index) => {
            const done = index < current || current >= 3;
            const step = el("span", `step${done ? " done" : ""}${index === current ? " now" : ""}`);
            step.append(el("i", "", done ? "✓" : String(index + 1)), el("span", "", label));
            return index ? [el("span", "step-sep"), step] : [step];
        }),
    );
}

/**
 * Progress lives in the gallery's own panel (no dialog), so the photographer
 * can look at other galleries meanwhile; it shows only on the gallery being
 * worked on.
 */
/**
 * App-bar pill while the app works on a gallery, whichever gallery is on
 * screen: what it is doing and how far. Clicking it goes to that gallery.
 */
function renderActivity() {
    const s = state.strings;
    if (!s || !state.syncBusy || !state.syncTarget) {
        hide(els.activityPill);
        return;
    }
    show(els.activityPill);
    const mode = state.syncTarget.mode;
    const view = syncProgressView(state.progress || { phase: "manifest" }, s);
    const verb = mode === "review" ? s.reviewing : s.applyingShort;
    const percent = typeof view.ratio === "number" ? ` · ${Math.round(view.ratio * 100)}%` : "";
    els.activityText.textContent = `${verb} ${state.syncTarget.name || ""}${percent}`;
    els.activityPill.classList.toggle("indeterminate", typeof view.ratio !== "number");
    els.activityFill.style.width = typeof view.ratio === "number" ? `${Math.max(4, view.ratio * 100)}%` : "";
    // On the gallery being worked on, the pill only repeats the panel.
    els.activityPill.classList.toggle("here", state.syncTarget.galleryId === state.currentGalleryId);
}

function renderProgress() {
    const s = state.strings;
    if (!s) return;
    renderActivity();
    const here =
        state.syncBusy &&
        state.syncTarget?.galleryId === state.currentGalleryId &&
        state.tab === "changes";
    if (!here) {
        hide(els.progressWrap);
        return;
    }
    show(els.progressWrap);
    const mode = state.syncTarget?.mode;
    const view = syncProgressView(state.progress || { phase: "manifest" }, s);
    const title =
        mode === "edited"
            ? s.creatingEditedGallery
            : mode === "apply"
              ? s.applyingGallery
              : s.reviewingGallery;
    renderSteps(els.progressSteps, mode === "review" ? 0 : 2);
    els.progressTitle.textContent = fmt(title, { name: state.syncTarget?.name || "" });
    els.progressBar.classList.toggle("indeterminate", typeof view.ratio !== "number");
    paintBar(els.progressFill, els.progressPercent, view.ratio);
    els.progressText.textContent = [view.title, view.detail].filter(Boolean).join(" · ");
    els.progressHint.textContent = s.progressBrowseHint;
}

/** Gallery a report belongs to (error reports carry it too). */
function reportGalleryId(report) {
    return report?.galleryId || null;
}

/** How many things an apply actually did. */
function reportMoved(report) {
    return (
        (report.downloaded?.length || 0) +
        (report.uploaded?.length || 0) +
        (report.trashedLocal?.length || 0) +
        (report.deletedRemote?.length || 0) +
        (report.remoteDeletedResolved || 0) +
        (report.createdGalleries?.length || 0) +
        (report.ratingsResult?.rated || 0)
    );
}

/** Files left undone by an apply: failed, or changed after the review. */
function reportIssues(report) {
    return (report.errors?.length || 0) + (report.skippedChanged?.length || 0);
}

/**
 * The "Done" card: a summary in chips and the file list folded away. What
 * needs an action (failed or changed files) is a notice above the tabs, not
 * a line in here.
 */
function renderReport() {
    const s = state.strings;
    const report = state.report;
    const here =
        report &&
        reportGalleryId(report) === state.currentGalleryId &&
        state.tab === "changes" &&
        !(state.syncBusy && state.syncTarget?.galleryId === state.currentGalleryId);
    if (!s || !here) {
        hide(els.report);
        return;
    }
    show(els.report);
    const moved = reportMoved(report);
    const issues = reportIssues(report);
    // A command that failed outright has no counters: only its message.
    const failed = issues > 0 && moved === 0 && !report.downloaded?.length && !report.planId;
    const idle = moved === 0 && issues === 0;
    els.reportSummary.textContent = failed
        ? s.syncFailed
        : idle
          ? s.inSync
          : issues
            ? fmt(s.reportDoneIssues, { n: issues })
            : fmt(s.reportDone, { n: moved });
    els.reportIcon.classList.toggle("error", failed);
    els.reportIconUse.setAttribute("href", failed ? "#i-alert" : "#i-check");
    els.reportSummary.parentElement.className = `report-title ${failed ? "error" : "ok"}`;
    els.reportTime.textContent = new Date().toLocaleTimeString(
        state.lang === "es" ? "es-ES" : "en-US",
        { hour: "2-digit", minute: "2-digit" },
    );
    els.reportSteps.classList.toggle("hidden", failed || idle);
    if (!failed && !idle) renderSteps(els.reportSteps, 3);

    const chips = [
        [s.chipDownloaded, report.downloaded?.length],
        [s.chipUploaded, report.uploaded?.length],
        [s.chipRaw, report.uploadedRaw?.length],
        [s.chipTrashed, report.trashedLocal?.length],
        [s.chipDeletedRemote, report.deletedRemote?.length],
        [s.chipResolved, report.remoteDeletedResolved],
        [s.chipRated, report.ratingsResult?.rated],
        [s.chipCreated, report.createdGalleries?.length],
        [s.chipConflicts, report.conflicts?.length],
    ];
    els.reportCounts.replaceChildren(
        ...chips
            .filter(([, n]) => n > 0)
            .map(([label, n]) => el("span", "count-chip", fmt(label, { n }))),
    );
    if (issues > 0 && !failed) {
        els.reportCounts.appendChild(el("span", "count-chip warn", fmt(s.chipNotDone, { n: issues })));
    }
    els.reportCounts.classList.toggle("hidden", els.reportCounts.childElementCount === 0);

    const lines = [];
    const add = (text, cls = "report-file") => lines.push(el("div", cls, text));
    if (failed) {
        for (const error of report.errors || []) {
            add(error.message || String(error), "report-error");
        }
    }
    for (const warning of report.warnings || []) add(warningText(warning), "report-warning");
    if ((report.conflicts || []).length > 0) add(s.conflictHint, "report-warning");
    for (const conflict of report.conflicts || []) {
        add(
            fmt(s.conflictDetail, {
                filename: conflict.local?.filename || conflict.remote?.filename || "—",
                remote: conflict.remote?.versionCount ?? 1,
                remoteSize: formatBytes(conflict.remote?.size || 0),
                localSize: formatBytes(conflict.local?.size || 0),
            }),
            "report-warning",
        );
    }
    for (const item of report.trashedLocal || []) add(`${s.deletionLocalDelete}: ${item.filename}`);
    for (const item of report.deletedRemote || []) add(`${s.reportDeletedRemote}: ${item}`);
    for (const item of report.uploadedRaw || []) {
        add(`${s.uploadedFiles}: ${item.filename} — ${s.rawEarlierVersion}`);
    }
    for (const item of report.uploaded || []) {
        const version = item.versionNumber ? ` (v${item.versionNumber})` : "";
        const reason = item.reason === "modified" ? s.localModifiedReason : s.localNewReason;
        add(`${s.uploadedFiles}: ${item.filename}${version} — ${reason}`);
    }
    for (const item of report.downloaded || []) add(`${s.downloadedFiles}: ${item.filename}`);
    if (report.ratingsResult?.rated) add(fmt(s.ratingsResult, { n: report.ratingsResult.rated }));
    els.reportFiles.replaceChildren(...lines);
    // A failure is short and is the whole point of the card: keep it open.
    els.reportFilesWrap.classList.toggle("hidden", lines.length === 0);
    els.reportFilesWrap.open = failed;
    els.reportFilesToggle.textContent = fmt(s.showFiles, { n: lines.length });

    const rawKept = report.rawKeptLocal || [];
    els.reportRaw.textContent = rawKept.length ? fmt(s.rawKeptLocal, { n: rawKept.length }) : "";
    els.reportRaw.title = rawKept.join("\n");
    els.reportRaw.classList.toggle("hidden", rawKept.length === 0);

    const ignoredLocal = report.ignoredLocal || [];
    const ignoredRemote = report.ignoredRemote || [];
    if (ignoredLocal.length === 0 && ignoredRemote.length === 0) {
        hide(els.reportIgnored);
    } else {
        show(els.reportIgnored);
        const parts = [];
        if (ignoredLocal.length > 0) parts.push(fmt(s.ignoredLocal, { n: ignoredLocal.length }));
        if (ignoredRemote.length > 0) parts.push(fmt(s.ignoredRemote, { n: ignoredRemote.length }));
        els.reportIgnoredText.textContent = parts.join(" · ");
        els.btnIncludeIgnored.textContent = s.includeIgnored;
    }
}

/* Notices
 *
 * Everything that asks the photographer to act is a notice: one component
 * with its buttons, shown in two fixed places — above the tabs of the
 * gallery it is about, and on the home page under "Needs your attention".
 * Dialogs are kept for confirming something irreversible that was just
 * pressed (delete in Picstome, unlink, log out).
 */

/** A notice element. Its buttons carry `data-action` and `data-gallery-id`. */
function noticeView(notice) {
    const card = el("div", `notice ${notice.tone}${notice.compact ? " compact" : ""}`);
    if (notice.opens) {
        card.classList.add("clickable");
        card.dataset.open = notice.galleryId;
        card.tabIndex = 0;
        card.title = state.strings?.actionOpen || "";
    }
    const badge = el("span", "notice-icon");
    if (notice.cover) {
        const img = el("img", "notice-cover");
        img.src = notice.cover;
        img.alt = "";
        badge.classList.add("has-cover");
        badge.appendChild(img);
    } else if (notice.initial) {
        badge.classList.add("has-initial");
        badge.textContent = notice.initial;
    } else {
        badge.appendChild(icon(notice.icon || "alert"));
    }
    const body = el("div", "notice-body");
    body.appendChild(el("strong", "notice-title", notice.title));
    if (notice.text) body.appendChild(el("p", "notice-text", notice.text));
    const actions = el("div", "notice-actions");
    for (const action of notice.actions || []) {
        const button = el("button", action.kind || "secondary", action.label);
        button.type = "button";
        button.dataset.action = action.action;
        if (notice.galleryId) button.dataset.galleryId = notice.galleryId;
        button.disabled = Boolean(action.disabled);
        actions.appendChild(button);
    }
    card.append(badge, body, actions);
    return card;
}

/** "IMG_1.jpg, IMG_2.jpg and 3 more" — never a wall of names. */
function fileList(names, max = 3) {
    const list = (names || []).map(String);
    if (list.length <= max) return list.join(", ");
    const more = state.lang === "es" ? `y ${list.length - max} más` : `and ${list.length - max} more`;
    return `${list.slice(0, max).join(", ")} ${more}`;
}

/** The notices of one gallery, most urgent first. */
function galleryNotices(gallery, s) {
    const id = gallery.galleryId;
    const busy = state.syncBusy;
    const notices = [];
    if (state.goneGalleries.has(id)) {
        notices.push({
            tone: "warn",
            icon: "cloud-off",
            title: s.noticeGoneTitle,
            text: s.noticeGoneText,
            actions: [{ action: "unlink", label: s.actionUnlink, disabled: busy }],
        });
        return notices;
    }
    if (!gallery.exists) {
        notices.push({
            tone: "warn",
            icon: "folder",
            title: s.noticeFolderTitle,
            text: fmt(s.noticeFolderText, { path: gallery.localPath }),
            actions: [
                { action: "unlink", label: s.actionUnlink, kind: "ghost danger-text", disabled: busy },
                { action: "locate", label: s.actionLocate, kind: "primary", disabled: busy },
            ],
        });
    }
    const attention = gallery.attention;
    if (attention?.error) {
        notices.push({
            tone: "error",
            icon: "alert",
            title: s.noticeErrorTitle,
            text: String(attention.error),
            actions: [
                { action: "dismiss", label: s.actionDismiss, kind: "ghost" },
                { action: "review", label: s.actionReviewAgain, disabled: busy || !gallery.exists },
            ],
        });
    }
    const failed = attention?.failed || [];
    if (failed.length > 0) {
        notices.push({
            tone: "error",
            icon: "alert",
            title: fmt(s.noticeFailedTitle, { n: failed.length }),
            text: fmt(s.noticeFailedText, { n: failed.length, files: fileList(failed) }),
            actions: [
                { action: "dismiss", label: s.actionDismiss, kind: "ghost" },
                { action: "review", label: s.actionReviewAgain, disabled: busy || !gallery.exists },
            ],
        });
    }
    const changed = attention?.changed || [];
    if (changed.length > 0) {
        notices.push({
            tone: "warn",
            icon: "pencil",
            title: fmt(s.noticeChangedTitle, { n: changed.length }),
            text: fmt(s.noticeChangedText, { files: fileList(changed) }),
            actions: [
                { action: "dismiss", label: s.actionDismiss, kind: "ghost" },
                { action: "review", label: s.actionReviewAgain, disabled: busy || !gallery.exists },
            ],
        });
    }
    const edited = state.editedProposals[id] || [];
    if (edited.length > 0) {
        notices.push({
            tone: "info",
            icon: "folder",
            title: s.editedFolderPromptTitle,
            text: editedProposalText(edited, s),
            actions: [
                { action: "edited-later", label: s.actionNotNow, kind: "ghost" },
                { action: "edited-create", label: s.editedFolderCreateUpload, kind: "primary", disabled: busy },
            ],
        });
    }
    return notices.map((notice) => ({ ...notice, galleryId: id }));
}

/** Strongest tone of a gallery's notices, for its dot in the sidebar. */
function galleryTone(gallery) {
    const s = state.strings;
    if (!s) return null;
    const tones = galleryNotices(gallery, s).map((notice) => notice.tone);
    return ["error", "warn", "info"].find((tone) => tones.includes(tone)) || null;
}

/**
 * Home: one line per gallery that needs something, plus a newer app version.
 * The button does the gallery's most urgent action, or opens it.
 */
function homeNotices(s) {
    const notices = [];
    for (const gallery of sortedGalleries()) {
        const own = galleryNotices(gallery, s);
        if (own.length === 0) continue;
        const parts = [];
        if (state.goneGalleries.has(gallery.galleryId)) parts.push(s.noticeGoneTitle);
        else if (!gallery.exists) parts.push(s.noticeFolderShort);
        const attention = gallery.attention;
        if (attention?.error) parts.push(s.noticeErrorTitle);
        if (attention?.failed?.length) parts.push(fmt(s.attentionFailed, { n: attention.failed.length }));
        if (attention?.changed?.length) parts.push(fmt(s.attentionChanged, { n: attention.changed.length }));
        if (state.editedProposals[gallery.galleryId]?.length) parts.push(s.editedFolderPromptTitle);
        const tone = ["error", "warn", "info"].find((t) => own.some((n) => n.tone === t));
        const gone = state.goneGalleries.has(gallery.galleryId);
        const actions = [];
        if (gone || !gallery.exists) {
            actions.push({ action: "unlink", label: s.actionUnlink, kind: "ghost danger-text", disabled: state.syncBusy });
        }
        if (!gallery.exists && !gone) {
            actions.push({ action: "locate", label: s.actionLocate, kind: "primary", disabled: state.syncBusy });
        }
        notices.push({
            tone,
            compact: true,
            opens: true,
            galleryId: gallery.galleryId,
            cover: state.covers[gallery.galleryId],
            initial: state.covers[gallery.galleryId] ? null : initial(gallery.name),
            title: gallery.name,
            text: parts.join(" · "),
            actions,
        });
    }
    const update = pendingUpdate();
    if (update) notices.push(updateNotice(update, s));
    return notices;
}

/** The newer version, unless the photographer said "Not now" to it. */
function pendingUpdate() {
    const update = state.update;
    if (!update?.available || !update.url) return null;
    if (state.updateDismissed === update.latestVersion) return null;
    return update;
}

function updateNotice(update, s) {
    return {
        tone: "info",
        compact: true,
        icon: "info",
        title: fmt(s.noticeUpdateTitle, { latest: update.latestVersion || "?" }),
        text: fmt(s.noticeUpdateText, {
            current: update.currentVersion || state.config.appVersion || "?",
        }),
        actions: [
            { action: "update-later", label: s.actionNotNow, kind: "ghost" },
            { action: "update", label: s.actionDownload },
        ],
    };
}

/** Account chip dot and menu item when a newer version is out. */
function renderUpdate() {
    const s = state.strings;
    if (!s) return;
    const update = state.update?.available && state.update.url ? state.update : null;
    els.accountDot.classList.toggle("hidden", !pendingUpdate());
    els.btnUpdateApp.classList.toggle("hidden", !update);
    if (update) setLabel(els.btnUpdateApp, fmt(s.updateMenuItem, { latest: update.latestVersion || "?" }));
}

/** Run a notice button. */
async function runNoticeAction(action, galleryId) {
    switch (action) {
        case "open":
            await openGallery(galleryId);
            break;
        case "locate":
            await locateGallery(galleryId);
            break;
        case "unlink":
            await confirmUnlink(galleryId);
            break;
        case "review":
            if (galleryId !== state.currentGalleryId) await openGallery(galleryId);
            await reviewCurrent();
            break;
        case "dismiss":
            await dismissAttention(galleryId);
            break;
        case "edited-create":
            await createEditedGalleries(galleryId);
            break;
        case "edited-later":
            delete state.editedProposals[galleryId];
            renderAll();
            break;
        case "update":
            if (state.update?.url) await invoke("open_update_page", { url: state.update.url });
            break;
        case "update-later":
            state.updateDismissed = state.update?.latestVersion || null;
            renderAll();
            break;
        default:
            break;
    }
}

/** Hide a gallery's "last apply" notices; the history keeps the outcome. */
async function dismissAttention(galleryId) {
    try {
        await invoke("dismiss_attention", { galleryId });
    } catch {
        return;
    }
    await refreshState();
    if (galleryId === state.currentGalleryId) refreshLog();
}

/* Finish signal
 *
 * A soft two-note chime when an apply ends, and a system notification when
 * the app is in the background (the photographer went to do something else
 * during a long download). WebKit only plays audio from a context created
 * during a click, so the context is made on the first click and reused.
 */
let chimeContext = null;
document.addEventListener(
    "pointerdown",
    () => {
        if (chimeContext) return;
        try {
            const Context = window.AudioContext || window.webkitAudioContext;
            if (Context) chimeContext = new Context();
        } catch {
            chimeContext = null;
        }
    },
    { capture: true },
);

function playChime() {
    const ctx = chimeContext;
    if (!ctx) return;
    try {
        if (ctx.state === "suspended") ctx.resume();
        const start = ctx.currentTime + 0.02;
        for (const [index, frequency] of [880, 1318.51].entries()) {
            const at = start + index * 0.13;
            const osc = ctx.createOscillator();
            const gain = ctx.createGain();
            osc.type = "sine";
            osc.frequency.value = frequency;
            gain.gain.setValueAtTime(0.0001, at);
            gain.gain.exponentialRampToValueAtTime(0.09, at + 0.02);
            gain.gain.exponentialRampToValueAtTime(0.0001, at + 0.6);
            osc.connect(gain).connect(ctx.destination);
            osc.start(at);
            osc.stop(at + 0.65);
        }
    } catch {
        // Sound is a nicety; never let it break the flow.
    }
}

/** Chime, plus a system notification if the window is not in front. */
async function signalFinished(title, body) {
    playChime();
    if (document.hasFocus()) return;
    try {
        await invoke("notify", { title, body });
    } catch {
        // Notifications may be disabled for the app; the toast still shows.
    }
}

/** A short message at the bottom that fades out: an echo, never the only way to learn something. */
let toastTimer = null;
function showToast(text) {
    els.toast.textContent = text;
    show(els.toast);
    clearTimeout(toastTimer);
    toastTimer = setTimeout(() => hide(els.toast), 4000);
}

function ratingTargetText() {
    if (state.rating.galleryId) {
        const gallery = state.galleries.find(
            (item) => item.galleryId === state.rating.galleryId,
        );
        return gallery?.localPath || "";
    }
    return state.rating.photosDir || state.config.photosDir || "";
}

function renderRating() {
    const s = state.strings;
    if (!s) return;
    if (!state.rating.open) {
        hide(els.ratingModal);
        return;
    }
    show(els.ratingModal);
    els.ratingTitle.textContent =
        state.rating.source === "favorites" ? s.ratingTitle : s.ratePhotosTitle;
    els.ratingSubtitle.textContent =
        state.rating.source === "favorites"
            ? fmt(s.favoritesFound, { n: state.rating.files.length })
            : s.ratePhotosHint;
    const target = ratingTargetText();
    els.ratingTarget.textContent = target || s.noFolder;
    els.btnRatingFolder.classList.toggle("hidden", Boolean(state.rating.galleryId || target));

    const value = Number(state.rating.value);
    for (const button of els.starButtons) {
        button.classList.toggle("active", Number(button.dataset.rating) <= value);
    }
    els.ratingValue.textContent = state.rating.value;

    els.btnRatingApply.disabled =
        state.rating.busy ||
        state.rating.files.length === 0 ||
        (!state.rating.galleryId && !target);
    els.btnRatingApply.textContent = state.rating.busy ? s.applying : s.applyRating;

    if (state.rating.result) {
        show(els.ratingResult);
        const result = state.rating.result;
        let cls = "ok";
        let text = fmt(s.rated, {
            n: result.rated,
            s: result.rated === 1 ? "" : "s",
        });
        if (result.notFound > 0) {
            cls = "warn";
            text += ` · ${fmt(s.notFoundCount, {
                n: result.notFound,
                s: result.notFound === 1 ? "" : "s",
            })}`;
        }
        if (result.errors > 0) {
            cls = "error";
            text += ` · ${fmt(s.errorCount, {
                n: result.errors,
                s: result.errors === 1 ? "" : "s",
            })}`;
        }
        els.ratingResult.className = `rating-result ${cls}`;
        const details = (result.details || [])
            .map((detail) =>
                detail.status === "ok"
                    ? detail.file
                    : `${detail.name} — ${detail.msg || detail.status}`,
            )
            .join("\n");
        els.ratingResult.textContent = details ? `${text}\n${details}` : text;
    } else {
        hide(els.ratingResult);
    }
}

/** Where a trashed file ended up, for log and result lines. */
function trashTarget(item, s) {
    return (
        item.trashPath ||
        (item.location === "gallery" ? s.deletionTrashGallery : s.deletionTrashSystem)
    );
}

/** Sum of two optional counters (old log entries may lack either). */
function sum(a, b) {
    return (Number(a) || 0) + (Number(b) || 0);
}

/** Header text and body lines for one activity-log entry. */
function logEntryView(entry, s) {
    const at = formatDate(entry.at);
    const lines = [];
    const add = (text, cls = "") => lines.push({ text, cls });

    if (entry.kind === "sync_error") {
        add(entry.message || "", "log-error");
        return { head: `${at} · ${s.syncFailed}`, lines };
    }

    if (entry.kind === "deletion") {
        const actions = {
            remote_delete: s.deletionRemoteDelete,
            delete_local: s.deletionLocalDelete,
            keep_local: s.deletionKeepLocal,
            upload: s.deletionUploadAgain,
        };
        const statuses = {
            deleted: s.deletionStatusDeleted,
            not_found: s.deletionStatusNotFound,
            failed: s.deletionStatusFailed,
        };
        const files = entry.files || [];
        for (const item of files) {
            const status = statuses[item.status];
            add(`${item.filename || item.id}${status ? ` — ${status}` : ""}`);
        }
        for (const item of entry.trashed || []) {
            add(`${item.filename} — ${fmt(s.trashedTo, { path: trashTarget(item, s) })}`);
        }
        for (const error of entry.errors || []) add(`${s.errors}: ${error}`, "log-error");
        return {
            head: `${at} · ${actions[entry.action] || entry.action} · ${files.length}`,
            lines,
        };
    }

    if (entry.kind === "rating") {
        const sources = {
            picstome: s.ratingSourcePicstome,
            favorites: s.ratingSourceFavorites,
        };
        const files = entry.files || [];
        for (const item of files.filter((file) => file.status === "ok")) {
            add(`${s.ratedFiles}: ${item.file || item.name}`);
        }
        for (const item of files.filter((file) => file.status !== "ok")) {
            add(`${item.name} — ${item.message || item.status}`, "log-error");
        }
        const summary = fmt(s.ratingLogLine, {
            stars: entry.rating === "mixed" ? "1–5" : entry.rating,
            n: entry.rated,
        });
        return {
            head: `${at} · ${summary} · ${sources[entry.source] || s.ratingSourceLink}`,
            lines,
        };
    }

    // Regular sync entry.
    const counts = entry.counts || {};
    for (const item of entry.uploaded || []) {
        const reason = item.reason === "modified" ? s.localModifiedReason : s.localNewReason;
        const version = item.versionNumber ? ` (v${item.versionNumber})` : "";
        add(`${s.uploadedFiles}: ${item.filename}${version} — ${reason}`);
    }
    const named = [
        [entry.downloaded, s.downloadedFiles],
        [entry.ignoredLocal, s.ignoredLocalFiles],
        [entry.ignoredRemote, s.ignoredRemoteFiles],
    ];
    for (const [names, label] of named) {
        for (const filename of names || []) add(`${label}: ${filename}`);
    }
    const items = [
        [entry.trashedLocal, s.deletionLocalDelete],
        [entry.localDeletedProposed, s.localDeletionProposed],
        [entry.remoteDeleted, s.remoteDeletionDetected],
    ];
    for (const [list, label] of items) {
        for (const item of list || []) add(`${label}: ${item.filename}`);
    }
    for (const item of entry.conflicts || []) {
        add(`${s.conflicts}: ${item.filename || item.remoteFilename || "—"}`);
    }
    for (const warning of entry.warnings || []) add(warningText(warning), "log-warning");
    for (const error of entry.errors || []) add(`${s.errors}: ${error}`, "log-error");

    const parts = [
        `${s.downloadedFiles}: ${sum(counts.remoteNew, counts.remoteModified)}`,
        `${s.uploadedFiles}: ${sum(counts.localNew, counts.localModified)}`,
        `${s.errors}: ${(entry.errors || []).length}`,
    ];
    return { head: `${at} · ${parts.join(" · ")}`, lines };
}

/** Title and icon of a history entry. */
function historyKind(entry, s) {
    switch (entry.kind) {
        case "sync_error":
            return { title: s.syncFailed, icon: "alert", bad: true };
        case "rating":
            return { title: s.historyRating, icon: "star", bad: false };
        case "deletion":
            return { title: s.historyDeletion, icon: "unlink", bad: false };
        default:
            return {
                title: s.historyApplied,
                icon: "check",
                bad: (entry.errors || []).length > 0 || (entry.skippedChanged || []).length > 0,
            };
    }
}

/**
 * History tab: every apply, rating and deletion of the gallery as a timeline,
 * newest first. Each entry folds its file list away.
 */
function renderHistory() {
    const s = state.strings;
    if (!s) return;
    const entries = state.syncLog.filter((entry) => entry.kind !== "dismissed");
    els.historyCount.textContent = entries.length ? String(entries.length) : "";
    const visible = Boolean(state.currentGalleryId) && state.tab === "history";
    els.history.classList.toggle("hidden", !visible);
    if (!visible) return;
    els.btnClearLog.classList.toggle("hidden", entries.length === 0);
    if (entries.length === 0) {
        els.historyEntries.replaceChildren(el("div", "log-empty", s.noActivity));
        return;
    }
    els.historyEntries.replaceChildren(
        ...entries.map((entry) => {
            const view = logEntryView(entry, s);
            const kind = historyKind(entry, s);
            const item = el("div", `timeline-item${kind.bad ? " bad" : ""}`);
            item.appendChild(el("p", "timeline-when", formatDate(entry.at)));
            const card = el(view.lines.length ? "details" : "div", "timeline-card");
            const head = el(view.lines.length ? "summary" : "div", "timeline-head");
            head.append(
                icon(kind.icon),
                el("strong", "", kind.title),
                el("span", "timeline-summary", view.head.split(" · ").slice(1).join(" · ")),
            );
            card.appendChild(head);
            if (view.lines.length) {
                const body = el("div", "log-entry-body");
                for (const line of view.lines) body.appendChild(el("div", line.cls, line.text));
                card.appendChild(body);
            }
            item.appendChild(card);
            return item;
        }),
    );
}

async function clearLog() {
    const galleryId = state.currentGalleryId;
    if (!galleryId) return;
    try {
        await invoke("clear_sync_log", { galleryId });
        state.syncLog = [];
        renderHistory();
    } catch {
        // Keep the existing log visible if the file cannot be cleared.
    }
}

async function refreshLog() {
    const galleryId = state.currentGalleryId;
    if (!galleryId) {
        state.syncLog = [];
        renderHistory();
        return;
    }
    try {
        state.syncLog = await invoke("get_sync_log", { galleryId });
    } catch {
        state.syncLog = [];
    }
    renderHistory();
}

/**
 * Ask what to upload for photos with a RAW file. Resolves `"jpeg_only"`,
 * `"jpeg_and_raw"` or `null` (cancelled: asked again next time).
 */
async function askRawMode({ title, message }) {
    const s = state.strings;
    const choice = await askChoice({
        title,
        message,
        confirmLabel: s.rawJpegOnly,
        altLabel: s.rawJpegAndRaw,
        danger: false,
    });
    if (choice === "confirm") return "jpeg_only";
    if (choice === "alt") return "jpeg_and_raw";
    return null;
}

function renderConfirm() {
    const modal = state.confirm;
    if (!modal.open) {
        hide(els.confirmModal);
        return;
    }
    show(els.confirmModal);
    els.confirmTitle.textContent = modal.title;
    els.confirmMessage.textContent = modal.message;
    els.btnConfirmOk.textContent = modal.confirmLabel;
    els.btnConfirmOk.className = modal.danger ? "danger" : "primary";
    els.btnConfirmAlt.textContent = modal.altLabel;
    els.btnConfirmAlt.classList.toggle("hidden", !modal.altLabel);
    els.btnConfirmCancel.textContent = modal.cancelLabel || state.strings?.cancel || "Cancel";
}

/** Close the dialog and answer `"confirm"`, `"alt"` or `null` (cancelled). */
function settleConfirm(choice) {
    const resolve = state.confirm.resolve;
    state.confirm = {
        open: false,
        kind: "",
        title: "",
        message: "",
        confirmLabel: "",
        altLabel: "",
        cancelLabel: "",
        danger: true,
        resolve: null,
    };
    renderConfirm();
    if (resolve) resolve(choice || null);
}

/**
 * Ask the photographer to choose. Resolves `"confirm"` for the main button,
 * `"alt"` for the optional second action and `null` when cancelled.
 */
function askChoice({
    kind = "",
    title,
    message,
    confirmLabel,
    altLabel = "",
    cancelLabel = "",
    danger = true,
}) {
    if (state.confirm.resolve) settleConfirm(null);
    return new Promise((resolve) => {
        state.confirm = {
            open: true,
            kind,
            title,
            message,
            confirmLabel,
            altLabel,
            cancelLabel,
            danger,
            resolve,
        };
        renderConfirm();
    });
}

/** Yes/no confirmation. */
async function askConfirm(options) {
    return (await askChoice(options)) === "confirm";
}

function renderAll() {
    applyStrings();
    renderAccount();
    renderRuntimeInfo();
    renderGalleryList();
    renderMain();
    renderProgress();
    renderReport();
    renderRating();
    renderFavorites();
    renderReview();
    renderConfirm();
    renderHistory();
    renderUpdate();
}

function setState(next) {
    if (!next) return;
    state.lang = next.lang || state.lang;
    state.strings = next.strings || state.strings;
    state.config = next.config || state.config;
    state.mock = Boolean(next.mock);
    state.auth = next.auth || state.auth;
    state.galleries = Array.isArray(next.galleries) ? next.galleries : [];
    maybeLoadRecentGalleries();
    if (
        state.currentGalleryId &&
        !state.galleries.some(
            (gallery) => gallery.galleryId === state.currentGalleryId,
        )
    ) {
        state.currentGalleryId = null;
    }
    // No gallery is auto-selected: the app opens on the home page.
    if (state.auth.connected) {
        loadCovers();
        loadAvatar();
    } else {
        state.avatar = null;
        state.avatarFor = null;
    }
    if (
        state.rating.open &&
        state.rating.galleryId &&
        !state.galleries.some(
            (gallery) => gallery.galleryId === state.rating.galleryId,
        )
    ) {
        state.rating.open = false;
    }
    renderAll();
    if (state.currentGalleryId) {
        refreshLog();
    } else {
        state.syncLog = [];
        renderHistory();
    }
}

async function refreshState() {
    const next = await invoke("get_state");
    setState(next);
    return next;
}

function filteredFavoritePhotos() {
    const query = state.favorites.query.trim().toLowerCase();
    if (!query) return state.favorites.items;
    return state.favorites.items.filter((photo) =>
        String(photo.filename || "")
            .toLowerCase()
            .includes(query),
    );
}

function favoritesTabText(items, tab) {
    const names = items.map((photo) => photo.filename).filter(Boolean);
    const stems = names.map(stem);
    if (tab === "lightroom") return stems.join(", ");
    if (tab === "captureone") return stems.join(" ");
    if (tab === "finder") return stems.join(" OR ");
    return names.join("\n");
}

function favoritesHintKey(tab) {
    if (tab === "lightroom") return "favoritesLightroomHint";
    if (tab === "captureone") return "favoritesCaptureOneHint";
    if (tab === "finder") return "favoritesFinderHint";
    return "favoritesTextHint";
}

function renderFavorites() {
    const s = state.strings;
    if (!s) return;
    if (!state.favorites.open) {
        hide(els.favoritesModal);
        return;
    }

    show(els.favoritesModal);
    const total = state.favorites.items.length;
    const favorites = state.favorites.items.filter((item) => item.isFavorite).length;
    const starred = state.favorites.items.filter((item) => item.rating != null).length;
    const items = filteredFavoritePhotos();
    const busy = state.favorites.busy;
    const text = busy || total === 0
        ? ""
        : favoritesTabText(items, state.favorites.tab);

    els.favoritesSubtitle.textContent = busy
        ? s.favoritesListLoading
        : total === 0
          ? s.favoritesListEmpty
          : favorites > 0 && starred > 0
            ? fmt(s.favoritesListMixed, { total, favorites, stars: starred })
            : starred > 0
              ? fmt(s.favoritesListStarsOnly, { n: starred })
              : fmt(s.favoritesListSubtitle, { n: favorites });
    els.favoritesFilter.disabled = busy || total === 0;
    els.favoritesText.value = text;
    els.btnFavoritesCopy.disabled = busy || !text;

    for (const button of els.favoritesTabButtons) {
        button.classList.toggle(
            "active",
            button.dataset.tab === state.favorites.tab,
        );
    }

    if (state.favorites.error) {
        show(els.favoritesResult);
        els.favoritesResult.className = "rating-result error";
        els.favoritesResult.textContent = state.favorites.error;
    } else {
        hide(els.favoritesResult);
    }

    els.favoritesHint.textContent = busy
        ? s.favoritesListLoading
        : total === 0
          ? s.favoritesListEmpty
          : items.length === 0
            ? s.favoritesFilterEmpty
            : s[favoritesHintKey(state.favorites.tab)] || "";
}

function closeFavorites() {
    state.favorites.open = false;
    renderFavorites();
}

async function openFavoritesList() {
    const gallery = currentGallery();
    if (!gallery) return;

    state.favorites = {
        open: true,
        galleryId: gallery.galleryId,
        items: [],
        tab: "lightroom",
        query: "",
        busy: true,
        error: null,
    };
    els.favoritesFilter.value = "";
    renderFavorites();

    try {
        const items = await invoke("get_gallery_favorites", {
            galleryId: gallery.galleryId,
        });
        if (
            !state.favorites.open ||
            state.favorites.galleryId !== gallery.galleryId
        ) {
            return;
        }
        state.favorites.items = Array.isArray(items) ? items : [];
    } catch (err) {
        if (!state.favorites.open) return;
        state.favorites.error = `${state.strings?.favoritesListLoadFailed || "Could not load favorites"}: ${
            err?.message || String(err)
        }`;
    } finally {
        if (state.favorites.galleryId === gallery.galleryId) {
            state.favorites.busy = false;
            renderFavorites();
        }
    }
}

function openRateLink({ files, rating, gallery }) {
    const requested = gallery
        ? state.galleries.find((item) => item.galleryId === gallery)
        : null;
    const current = currentGallery();
    const targetGallery = requested || current;
    state.rating = {
        open: true,
        files: Array.isArray(files) ? files : [],
        value: normalizeRating(rating || state.config.lastRating || "1"),
        galleryId: targetGallery?.galleryId || null,
        photosDir: targetGallery ? null : state.config.photosDir || null,
        source: "link",
        favorites: [],
        busy: false,
        result: null,
    };
    renderRating();
}

function isUnknownGalleryError(err) {
    const code = err?.code || err?.error?.code;
    return (
        code === "unknown_gallery" ||
        String(err?.message || err || "").includes("unknown_gallery")
    );
}

/** The gallery is gone from Picstome: say so in its notice (nothing is deleted). */
async function handleUnknownGallery(gallery) {
    state.goneGalleries.add(gallery.galleryId);
    state.report = null;
    await refreshState();
    renderAll();
}

/* Sync lifecycle
 *
 * `state.syncBusy` is owned by these functions only: it turns on before the
 * first backend call and off when the last one returns. Progress events update
 * the bars but never flip it, so a late or early "done" event cannot re-enable
 * the Sync button while the backend is still writing the snapshot.
 */

/**
 * Mark a backend operation on a gallery as running. `mode` is `"review"`
 * (working out the changes) or `"apply"` (moving files); it only changes
 * the wording of the progress dialog.
 */
function beginSync(galleryId, name, mode = "review") {
    state.syncTarget = { galleryId, name: name || "Gallery", mode };
    state.syncBusy = true;
    state.progress = { phase: "manifest", done: 0, total: 1 };
    state.report = null;
    if (galleryId === state.currentGalleryId) state.tab = "changes";
    renderAll();
}

function endSync() {
    state.syncBusy = false;
    state.syncTarget = null;
    state.progress = null;
}

/**
 * Map a failed sync command onto the UI. Returns true when the gallery no
 * longer exists in Picstome (the caller then skips its usual follow-up).
 */
async function handleSyncError(err, gallery) {
    if (isUnknownGalleryError(err)) {
        await handleUnknownGallery(gallery);
        return true;
    }
    state.report = syncErrorReport(err, gallery.galleryId);
    return false;
}

/* Review → Apply
 *
 * "Review changes" asks the backend for a plan (nothing moves), shows every
 * change grouped by direction with a choice per row, and applies only what
 * the photographer chose. Rows left on "Later" are proposed again by the
 * next review.
 */

/** Row choices offered per group, the first being the default. */
const REVIEW_OPTIONS = {
    downloads: ["apply", "later", "ignore"],
    uploads: ["apply", "later", "ignore"],
    uploadsFirstSync: ["apply", "later", "ignore", "trash"],
    remoteDeleted: ["later", "keep", "trash", "upload"],
    remoteDeletedWithRaw: ["later", "keep", "trash", "trash_raw", "upload"],
    localDeleted: ["later", "delete", "restore"],
    ratings: ["apply", "later"],
};

/** "★★★★☆" for 4 stars. */
function starsText(stars) {
    const n = Math.max(0, Math.min(5, Number(stars) || 0));
    return "★".repeat(n) + "☆".repeat(5 - n);
}

/** Rows shown per group before "Show all". */
const REVIEW_PREVIEW_ROWS = 8;

/** Plan whose RAW question was already opened; it is not asked twice. */
let rawPromptedPlan = null;

/** Label of a row choice. */
function reviewOptionLabel(group, option, s) {
    const labels = {
        apply:
            group === "downloads"
                ? s.optDownload
                : group === "ratings"
                  ? s.optWriteStars
                  : s.optUpload,
        later: s.optLater,
        ignore: s.optIgnore,
        trash: s.optTrash,
        trash_raw: s.optTrashWithRaw,
        keep: s.optKeep,
        upload: s.optUploadAgain,
        delete: s.optDeleteInPicstome,
        restore: s.optDownloadAgain,
    };
    return labels[option] || option;
}

/** Build the review state for a plan, every row on its default. */
function newReview(galleryId, plan) {
    const choices = {
        downloads: {},
        uploads: {},
        remoteDeleted: {},
        localDeleted: {},
        ratings: {},
    };
    const ratings = plan.ratings || {};
    for (const item of ratings.items || []) choices.ratings[item.id] = "apply";
    for (const item of ratings.needsRating || []) choices.ratings[item.id] = "apply";
    for (const item of plan.downloads) choices.downloads[item.id] = "apply";
    for (const item of plan.uploads) choices.uploads[item.relativePath] = "apply";
    for (const item of plan.remoteDeleted) choices.remoteDeleted[item.id] = "later";
    for (const item of plan.localDeleted) choices.localDeleted[item.id] = "later";
    return {
        galleryId,
        plan,
        choices,
        /** Favourites with a heart and no stars: they need a star value. */
        favouriteIds: new Set((ratings.needsRating || []).map((item) => item.id)),
        favouritesStars: null,
        massConfirm: "",
        /** Groups the photographer has opened; they start collapsed. */
        open: {},
        /** Groups showing every row instead of the first preview rows. */
        expanded: {},
    };
}

/** The groups of a plan, in the order they are shown. */
function reviewGroups(review, s) {
    const plan = review.plan;
    const size = (bytes) => (bytes ? formatBytes(bytes) : "");
    const meta = (...parts) => parts.filter(Boolean).join(" · ");
    return [
        {
            key: "downloads",
            title: s.groupDownloads,
            items: plan.downloads,
            id: (item) => item.id,
            name: (item) => item.filename,
            meta: (item) =>
                meta(item.reason === "modified" ? s.reasonModified : s.reasonNew, size(item.size)),
            options: REVIEW_OPTIONS.downloads,
        },
        {
            key: "uploads",
            title: s.groupUploads,
            items: plan.uploads,
            id: (item) => item.relativePath,
            name: (item) => item.relativePath,
            meta: (item) =>
                meta(
                    item.reason === "modified" ? s.reasonModifiedLocal : s.reasonNew,
                    size(item.size),
                    item.rawFirst?.length ? fmt(s.rawFirstTag, { raw: item.rawFirst.join(", ") }) : "",
                ),
            options: plan.firstSync ? REVIEW_OPTIONS.uploadsFirstSync : REVIEW_OPTIONS.uploads,
        },
        {
            key: "remoteDeleted",
            title: s.groupRemoteDeleted,
            items: plan.remoteDeleted,
            id: (item) => item.id,
            name: (item) => item.relativePath || item.filename,
            meta: (item) => (item.companions?.length ? `+ ${item.companions.join(", ")}` : ""),
            options: plan.remoteDeleted.some((item) => item.companions?.length)
                ? REVIEW_OPTIONS.remoteDeletedWithRaw
                : REVIEW_OPTIONS.remoteDeleted,
            rowOptions: (item) =>
                item.companions?.length
                    ? REVIEW_OPTIONS.remoteDeletedWithRaw
                    : REVIEW_OPTIONS.remoteDeleted,
            tone: "warn",
        },
        {
            key: "localDeleted",
            title: s.groupLocalDeleted,
            items: plan.localDeleted,
            id: (item) => item.id,
            name: (item) => item.filename,
            meta: () => "",
            options: REVIEW_OPTIONS.localDeleted,
            tone: "warn",
        },
        {
            key: "ratings",
            title: s.groupRatings,
            items: [...(plan.ratings?.items || []), ...(plan.ratings?.needsRating || [])],
            id: (item) => item.id,
            name: (item) => item.filename,
            meta: (item) => ratingRowMeta(review, item, s),
            options: REVIEW_OPTIONS.ratings,
        },
    ];
}

/**
 * What a ratings row will write: "★★★★☆ · before ★★☆☆☆", "Remove stars",
 * or, for a favourite without stars, the value chosen above the list.
 */
function ratingRowMeta(review, item, s) {
    if (review.favouriteIds.has(item.id)) {
        return review.favouritesStars
            ? fmt(s.favouriteStarsChosen, { stars: starsText(review.favouritesStars) })
            : s.favouriteStarsMissing;
    }
    const next = item.rating == null ? s.starsClear : starsText(item.rating);
    const before = item.appliedRating == null ? "" : fmt(s.starsBefore, { stars: starsText(item.appliedRating) });
    return [next, before].filter(Boolean).join(" · ");
}

/** Number of actions the photographer chose (everything not "Later"). */
function reviewActionCount(review) {
    let count = 0;
    for (const [group, choices] of Object.entries(review.choices)) {
        if (group === "ratings") continue;
        for (const choice of Object.values(choices)) if (choice !== "later") count += 1;
    }
    return count + reviewRatingIds(review).length;
}

/**
 * Photo ids whose stars will be written: ticked rows, except favourites
 * while no star value has been chosen for them.
 */
function reviewRatingIds(review) {
    return Object.entries(review.choices.ratings)
        .filter(([, choice]) => choice === "apply")
        .map(([id]) => id)
        .filter((id) => !review.favouriteIds.has(id) || review.favouritesStars);
}

/** How many photos the review would delete in Picstome. */
function reviewDeletes(review) {
    return Object.values(review.choices.localDeleted).filter((choice) => choice === "delete").length;
}

/**
 * The choices of a row (or of a whole group) as visible buttons. Every
 * option is on screen, so choosing never means opening a dropdown; the
 * current one is filled.
 */
function reviewChoices(group, options, value, s, { id = "", all = false } = {}) {
    const wrap = el("div", all ? "review-all-wrap" : "review-choices");
    for (const option of options) {
        const choice = reviewOptionLabel(group, option, s);
        const button = el(
            "button",
            `review-choice${all ? " review-all" : ""} tone-${option}${option === value ? " is-on" : ""}`,
            choice,
        );
        button.type = "button";
        button.dataset.group = group;
        button.dataset.choice = option;
        if (id) button.dataset.id = id;
        button.setAttribute("aria-pressed", String(option === value));
        wrap.appendChild(button);
    }
    return wrap;
}

/** "Subir · 3", "Más tarde · 1": the group at a glance while collapsed. */
function reviewGroupSummary(review, group, s) {
    const counts = new Map();
    for (const item of group.items) {
        const choice = review.choices[group.key]?.[group.id(item)];
        if (!choice) continue;
        counts.set(choice, (counts.get(choice) || 0) + 1);
    }
    const order = group.options || [];
    return [...counts.entries()]
        .sort((a, b) => order.indexOf(a[0]) - order.indexOf(b[0]))
        .map(([choice, n]) => {
            const chip = el(
                "span",
                `review-chip tone-${choice}`,
                reviewOptionLabel(group.key, choice, s),
            );
            chip.appendChild(el("span", "review-chip-count", String(n)));
            return chip;
        });
}

/** The one choice every row shares, or "" when the group is mixed. */
function reviewCommonChoice(review, group) {
    let shared;
    for (const item of group.items) {
        const choice = review.choices[group.key]?.[group.id(item)];
        if (shared === undefined) shared = choice;
        else if (choice !== shared) return "";
    }
    return shared || "";
}

/**
 * One collapsible group. The header and the group-wide "Set all" bar stay
 * visible; only the individual rows fold away behind "Review rows".
 */
function renderReviewGroup(review, group, s) {
    const section = el("section", `review-group ${group.tone || ""}`.trim());
    section.dataset.group = group.key;
    const open = Boolean(review.open[group.key]);

    const head = el("div", "review-group-head");
    const title = el("div", "review-group-title");
    title.append(
        el("span", "review-group-name", group.title),
        el("span", "review-count", String(group.items.length)),
    );
    head.appendChild(title);
    // A shared choice is already visible in the "Set all" bar; when the rows
    // disagree, the chips explain the mix without opening them.
    const common = reviewCommonChoice(review, group);
    if (!common) {
        const summary = el("div", "review-group-summary");
        summary.append(...reviewGroupSummary(review, group, s));
        head.appendChild(summary);
    }
    section.appendChild(head);

    const body = el("div", "review-group-body");
    body.id = `review-body-${group.key}`;
    if (!open) body.classList.add("hidden");

    const allWrap = el("div", "review-setall");
    allWrap.appendChild(el("span", "review-all-label", s.reviewSetAll));
    allWrap.appendChild(reviewChoices(group.key, group.options, common, s, { all: true }));
    const rowsToggle = el("button", "review-rows-toggle");
    rowsToggle.type = "button";
    rowsToggle.dataset.toggle = group.key;
    rowsToggle.setAttribute("aria-expanded", String(open));
    rowsToggle.setAttribute("aria-controls", body.id);
    rowsToggle.append(
        icon("chevron", "review-chevron"),
        el("span", "", open ? s.reviewCloseFiles : s.reviewOpenFiles),
    );
    allWrap.appendChild(rowsToggle);
    section.appendChild(allWrap);

    if (group.key === "ratings") renderFavouriteStars(review, body, s);

    const expanded = review.expanded[group.key];
    const visible = expanded ? group.items : group.items.slice(0, REVIEW_PREVIEW_ROWS);
    const list = el("div", "review-rows");
    for (const item of visible) {
        const id = group.id(item);
        const choice = review.choices[group.key][id];
        const row = el("div", `review-row choice-${choice}`);
        const text = el("div", "review-row-text");
        text.append(el("span", "review-row-name", group.name(item)));
        const meta = group.meta(item);
        if (meta) text.append(el("span", "review-row-meta", meta));
        const options = (group.rowOptions || (() => group.options))(item);
        row.append(text, reviewChoices(group.key, options, choice, s, { id }));
        list.appendChild(row);
    }
    body.appendChild(list);
    if (!expanded && group.items.length > visible.length) {
        const more = el("button", "list-toggle", fmt(s.showAll, { n: group.items.length }));
        more.type = "button";
        more.dataset.expand = group.key;
        body.appendChild(more);
    }
    section.appendChild(body);
    // The mass-delete guard stays visible even if the rows are folded away:
    // it is what keeps Apply disabled until typed.
    if (group.key === "localDeleted") renderMassDeleteGuard(review, section, s);
    return section;
}

/** The RAW question, at the top of the review and with a button to answer it. */
function renderRawDecision(review, s) {
    const plan = review.plan;
    if (!plan.rawDecisionNeeded) return null;
    const section = el("section", "review-group raw-decision");
    const head = el("div", "review-group-head");
    const title = el("h3", "", fmt(s.rawDecisionTitle, { n: plan.rawDecisionNeeded }));
    const button = el("button", "primary small", s.rawChooseNow);
    button.type = "button";
    button.dataset.rawChoose = "1";
    head.append(title, button);
    section.append(head, el("p", "hint", s.rawDecisionMessage));
    return section;
}

/** Typed confirmation when the review deletes a large share in Picstome. */
function renderMassDeleteGuard(review, section, s) {
    const deletes = reviewDeletes(review);
    if (!review.plan.massDelete || deletes === 0) return;
    const total = review.plan.remoteTotal || 1;
    const box = el("div", "review-note mass-delete");
    box.appendChild(
        el("p", "", fmt(s.massDeleteWarning, { n: deletes, percent: Math.round((deletes / total) * 100) })),
    );
    const input = el("input", "mass-delete-input");
    input.id = "massDeleteConfirm";
    input.inputMode = "numeric";
    input.placeholder = fmt(s.massDeletePlaceholder, { n: deletes });
    input.value = review.massConfirm;
    box.appendChild(input);
    section.appendChild(box);
}

/** Star value for every favourite that has a heart but no stars. */
function renderFavouriteStars(review, section, s) {
    const favourites = review.favouriteIds.size;
    if (favourites === 0) return;
    const box = el("div", "review-note");
    box.appendChild(el("span", "", fmt(s.ratingsFavourites, { n: favourites })));
    const select = el("select", "review-select");
    select.id = "reviewFavouriteStars";
    const skip = el("option", "", s.ratingsFavouritesSkip);
    skip.value = "";
    select.appendChild(skip);
    for (let stars = 5; stars >= 1; stars -= 1) {
        const option = el("option", "", starsText(stars));
        option.value = String(stars);
        option.selected = review.favouritesStars === stars;
        select.appendChild(option);
    }
    box.appendChild(select);
    section.appendChild(box);
}

function renderReviewNotes(plan, s) {
    const lines = [
        ...plan.conflicts.map((item) =>
            fmt(s.conflictDetail, {
                filename: item.local?.filename || item.remote?.filename || "—",
                remote: item.remote?.versionCount ?? 1,
                remoteSize: formatBytes(item.remote?.size || 0),
                localSize: formatBytes(item.local?.size || 0),
            }),
        ),
        ...(plan.editedFoldersLinked || []).map((folder) =>
            fmt(s.editedFolderLinked, { folder }),
        ),
        ...plan.warnings.map(warningText),
        ...plan.errors.map((error) => `${error.path || error.filename || "—"} — ${error.message}`),
    ];
    if (lines.length === 0) return null;
    const section = el("section", "review-group notes");
    const head = el("div", "review-group-head");
    head.appendChild(el("h3", "", plan.conflicts.length ? s.groupConflicts : s.groupNotes));
    section.appendChild(head);
    if (plan.conflicts.length) section.appendChild(el("p", "hint", s.groupConflictsHint));
    for (const line of lines) section.appendChild(el("div", "review-note-line", line));
    return section;
}

/** Note for the gallery created from an edited folder, with a shortcut. */
function renderEditedResult(s) {
    const result = state.editedResult;
    if (!result) return null;
    const section = el("section", "review-group notes edited-result");
    const head = el("div", "review-group-head");
    head.appendChild(el("h3", "", s.editedGalleryDoneTitle));
    section.appendChild(head);
    const created = result.created || [];
    if (created.length === 1) {
        section.appendChild(
            el(
                "div",
                "review-note-line",
                fmt(s.editedGalleryDone, {
                    name: created[0].name,
                    n: result.uploaded || 0,
                }),
            ),
        );
    } else if (created.length > 1) {
        section.appendChild(
            el(
                "div",
                "review-note-line",
                fmt(s.editedGalleriesDone, {
                    n: created.length,
                    uploaded: result.uploaded || 0,
                }),
            ),
        );
    }
    for (const item of created) {
        const open = el(
            "button",
            "secondary small review-open-edited",
            fmt(s.openEditedGallery, { name: item.name }),
        );
        open.type = "button";
        open.dataset.galleryId = item.id;
        section.appendChild(open);
    }
    const errors = result.errors || [];
    if (errors.length > 0) {
        section.appendChild(
            el("div", "report-error", fmt(s.editedGalleryErrors, { n: errors.length })),
        );
        for (const error of errors.slice(0, 3)) {
            section.appendChild(el("div", "report-error", error.message || String(error)));
        }
    }
    return section;
}

function renderReview() {
    const s = state.strings;
    const review = state.review;
    const visible = Boolean(
        s &&
            review &&
            review.galleryId === state.currentGalleryId &&
            state.tab === "changes" &&
            !(state.syncBusy && state.syncTarget?.galleryId === review.galleryId),
    );
    els.review.classList.toggle("hidden", !visible);
    els.reviewBar.classList.toggle("hidden", !visible);
    if (!visible) return;
    renderSteps(els.reviewSteps, 1);

    const plan = review.plan;
    els.reviewTitle.textContent = s.reviewTitle;
    els.reviewHint.textContent = plan.firstSync ? s.reviewFirstSyncHint : s.reviewHint;
    const groups = reviewGroups(review, s).filter((group) => group.items.length > 0);
    const allOpen = groups.length > 0 && groups.every((group) => review.open[group.key]);
    els.btnReviewToggleAll.classList.toggle("hidden", groups.length < 2);
    els.btnReviewToggleAll.textContent = allOpen ? s.reviewCollapseAll : s.reviewExpandAll;
    const nodes = [];
    const rawDecision = renderRawDecision(review, s);
    if (rawDecision) nodes.push(rawDecision);
    nodes.push(...groups.map((group) => renderReviewGroup(review, group, s)));
    if (plan.rawKeptLocal?.length) {
        nodes.push(el("p", "hint raw-kept", fmt(s.rawKeptLocal, { n: plan.rawKeptLocal.length })));
    }
    const notes = renderReviewNotes(plan, s);
    if (notes) nodes.push(notes);
    const editedResult = renderEditedResult(s);
    if (editedResult) nodes.unshift(editedResult);
    els.reviewGroups.replaceChildren(...nodes);

    els.btnReviewDiscard.textContent = s.reviewDiscard;
    updateReviewBar();
}

/**
 * Summary and Apply button. Kept separate from `renderReview` so typing the
 * mass-delete confirmation does not redraw (and unfocus) the input.
 */
function updateReviewBar() {
    const s = state.strings;
    const review = state.review;
    if (!s || !review) return;
    const count = reviewActionCount(review);
    const deletes = reviewDeletes(review);
    const confirmed = !review.plan.massDelete || deletes === 0 || Number(review.massConfirm) === deletes;
    els.reviewSummary.textContent = count ? fmt(s.reviewSelected, { n: count }) : s.reviewNothingSelected;
    els.btnReviewApply.textContent = fmt(s.reviewApply, { n: count });
    els.btnReviewApply.disabled = count === 0 || !confirmed;
}

/** An empty report, shown as "Everything is in sync". */
function inSyncReport(galleryId) {
    return { galleryId, counts: {}, downloaded: [], uploaded: [], conflicts: [], errors: [], warnings: [] };
}

/** Show a fresh plan: the review, or "in sync" when there is nothing to do. */
function showPlan(galleryId, plan) {
    const hasWork =
        plan.downloads.length ||
        plan.uploads.length ||
        plan.rawDecisionNeeded ||
        plan.remoteDeleted.length ||
        plan.localDeleted.length ||
        plan.conflicts.length ||
        plan.errors.length ||
        (plan.editedFolders || []).length ||
        (plan.ratings?.items || []).length ||
        (plan.ratings?.needsRating || []).length;
    state.review = hasWork ? newReview(galleryId, plan) : null;
    state.report = hasWork ? null : inSyncReport(galleryId);
    state.editedResult = null;
    // The RAW question decides what the upload rows even contain, so ask it
    // up front instead of leaving a group that looks empty.
    if (state.review && galleryId === state.currentGalleryId) offerRawDecision(plan);
}

/**
 * Ask once per plan what to upload for photos that have a RAW file. The
 * dialog is also reachable later from the top card of the review.
 */
function offerRawDecision(plan, force = false) {
    if (!plan?.rawDecisionNeeded || state.syncBusy) return;
    const key = plan.id || plan.name || "raw";
    if (!force && rawPromptedPlan === key) return;
    rawPromptedPlan = key;
    askRawDecision(plan);
}

async function askRawDecision(plan) {
    const s = state.strings;
    const choice = await askChoice({
        kind: "raw",
        title: fmt(s.rawDecisionTitle, { n: plan.rawDecisionNeeded }),
        message: s.rawDecisionMessage,
        confirmLabel: s.rawJpegOnly,
        altLabel: s.rawJpegAndRaw,
        cancelLabel: s.rawDecideLater,
        danger: false,
    });
    if (!choice) return;
    await chooseRawInReview(choice === "confirm" ? "jpeg_only" : "jpeg_and_raw");
}

/** "We found the folder … with 12 photos…" for one or several edited folders. */
function editedProposalText(proposals, s) {
    const first = proposals[0];
    if (proposals.length === 1) {
        return fmt(
            first.photoshootId != null ? s.editedFolderPrompt : s.editedFolderPromptNoPhotoshoot,
            { folder: first.folder, n: first.photoCount, name: first.galleryName },
        );
    }
    return fmt(s.editedFoldersPrompt, {
        n: proposals.length,
        names: proposals.map((item) => item.galleryName).join(", "),
    });
}

/** Remember the edited subfolders a review found; they show as a notice. */
function offerEditedGallery(galleryId, plan) {
    const proposals = plan?.editedFolders || [];
    if (proposals.length > 0) state.editedProposals[galleryId] = proposals;
    else delete state.editedProposals[galleryId];
    renderAll();
}

/**
 * Create the galleries for the edited subfolders and upload their photos, in
 * one operation, from the notice's button.
 */
async function createEditedGalleries(galleryId) {
    const proposals = state.editedProposals[galleryId] || [];
    if (proposals.length === 0 || state.syncBusy) return;
    if (galleryId !== state.currentGalleryId) await openGallery(galleryId);
    const gallery = currentGallery();
    beginSync(galleryId, gallery?.name, "edited");
    try {
        const result = await invoke("create_edited_gallery", {
            galleryId,
            folders: proposals.map((item) => item.relativePath),
        });
        state.editedResult = result;
        delete state.editedProposals[galleryId];
    } catch (err) {
        state.editedResult = {
            created: [],
            uploaded: 0,
            downloaded: 0,
            errors: [
                {
                    phase: "edited_gallery",
                    filename: null,
                    path: null,
                    message: err?.message || String(err),
                },
            ],
        };
    } finally {
        endSync();
        await refreshState();
        renderAll();
    }
}

/** Review the selected gallery. */
async function reviewCurrent() {
    const gallery = currentGallery();
    if (!gallery || state.syncBusy) return;
    let plan = null;
    beginSync(gallery.galleryId, gallery.name);
    try {
        plan = await invoke("review_gallery", { galleryId: gallery.galleryId });
        endSync();
        showPlan(gallery.galleryId, plan);
    } catch (err) {
        endSync();
        if (await handleSyncError(err, gallery)) return;
    }
    renderAll();
    if (plan) offerEditedGallery(gallery.galleryId, plan);
}

/**
 * Link a Picstome gallery (asks for a folder when needed) and review it.
 */
async function linkAndReview(galleryId, name) {
    if (state.syncBusy) return;
    const label = name || "Gallery";
    beginSync(galleryId, label);
    let result = null;
    try {
        result = await invoke("start_sync", { galleryId, name });
    } catch (err) {
        endSync();
        if (await handleSyncError(err, { galleryId, name: label })) return;
        renderAll();
        return;
    }
    endSync();
    if (result?.canceled) {
        renderAll();
        return;
    }
    state.currentGalleryId = galleryId;
    state.tab = "changes";
    await refreshState();
    if (result?.plan) showPlan(galleryId, result.plan);
    renderAll();
    refreshLog();
    if (result?.plan) offerEditedGallery(galleryId, result.plan);
}

/** The backend selection for the choices of a review. */
function reviewSelection(review) {
    const pick = (group, value) =>
        Object.entries(review.choices[group])
            .filter(([, choice]) => choice === value)
            .map(([id]) => id);
    const actions = {
        keep: ["keep_local", false],
        trash: ["delete_local", false],
        trash_raw: ["delete_local", true],
        upload: ["upload", false],
    };
    return {
        downloads: pick("downloads", "apply"),
        ignoreRemote: pick("downloads", "ignore"),
        uploads: pick("uploads", "apply"),
        ignoreLocal: pick("uploads", "ignore"),
        trashLocal: pick("uploads", "trash"),
        deleteRemote: pick("localDeleted", "delete"),
        restore: pick("localDeleted", "restore"),
        confirmMassDelete: Number(review.massConfirm) || null,
        remoteDeleted: Object.entries(review.choices.remoteDeleted)
            .filter(([, choice]) => actions[choice])
            .map(([id, choice]) => ({ id, action: actions[choice][0], includeRaw: actions[choice][1] })),
    };
}

/** Apply the review, after a confirmation for anything destructive. */
async function applyReview() {
    const review = state.review;
    if (!review || state.syncBusy) return;
    const s = state.strings;
    const deletes = reviewDeletes(review);
    if (review.plan.massDelete && deletes > 0 && Number(review.massConfirm) !== deletes) {
        document.getElementById("massDeleteConfirm")?.focus();
        return;
    }
    if (deletes > 0) {
        const confirmed = await askConfirm({
            title: s.confirmRemoteDeleteTitle,
            message: fmt(s.confirmRemoteDeleteMessage, { n: deletes }),
            confirmLabel: s.confirmRemoteDeleteAction,
        });
        if (!confirmed) return;
    }
    const gallery = currentGallery();
    beginSync(review.galleryId, gallery?.name || review.plan.name, "apply");
    let applied = null;
    try {
        applied = await invoke("apply_review", {
            galleryId: review.galleryId,
            planId: review.plan.id,
            selection: reviewSelection(review),
            ratings: {
                apply: reviewRatingIds(review).length > 0,
                favouritesStars: review.favouritesStars,
                ids: reviewRatingIds(review),
            },
        });
        state.review = null;
        state.report = {
            ...applied.report,
            galleryId: review.galleryId,
            ratingsResult: applied.ratings || null,
        };
    } catch (err) {
        state.review = null;
        state.report = syncErrorReport(err, review.galleryId);
    } finally {
        endSync();
        await refreshState();
        renderAll();
        if (review.galleryId === state.currentGalleryId) refreshLog();
    }
    if (applied) {
        refreshCoverAfterSync(review.galleryId);
        const moved = reportMoved(state.report);
        const issues = reportIssues(state.report);
        const s = state.strings;
        const summary = [
            moved ? fmt(s.toastApplied, { n: moved }) : s.inSync,
            issues ? fmt(s.toastIssues, { n: issues }) : "",
        ]
            .filter(Boolean)
            .join(" · ");
        showToast(summary);
        const name = state.galleries.find((item) => item.galleryId === review.galleryId)?.name;
        signalFinished(s.notifyAppliedTitle, `${name || review.plan.name} · ${summary}`);
    } else if (state.report) {
        signalFinished(state.strings.syncFailed, review.plan.name || "");
    }
}

/** Forget the pending review. */
async function discardReview() {
    const review = state.review;
    state.review = null;
    state.editedResult = null;
    renderAll();
    if (review) {
        try {
            await invoke("discard_review", { galleryId: review.galleryId });
        } catch {
            // Nothing to undo: the review only lived in memory.
        }
    }
}

/** Answer the RAW question inside a review, then review again. */
async function chooseRawInReview(mode) {
    const review = state.review;
    if (!review) return;
    try {
        await invoke("set_gallery_raw_mode", { galleryId: review.galleryId, mode });
        await refreshState();
    } catch (err) {
        state.report = syncErrorReport(err, review.galleryId);
        renderAll();
        return;
    }
    await reviewCurrent();
}

/** A first sync is when a gallery gets its photos, and so its cover. */
function refreshCoverAfterSync(galleryId) {
    if (!state.covers[galleryId]) loadCovers(true);
}

async function applyRating() {
    if (state.rating.busy) return;
    const appliedState = state.rating;
    if (appliedState.files.length === 0) return;
    appliedState.busy = true;
    appliedState.result = null;
    renderRating();
    try {
        const result = await invoke("rate_files", {
            files: appliedState.files,
            rating: appliedState.value,
            photosDir: appliedState.photosDir,
            galleryId: appliedState.galleryId,
            favorites: appliedState.favorites,
        });
        appliedState.result = result;
        state.config.lastRating = appliedState.value;
        if (result.errors === 0 && result.rated > 0) {
            setTimeout(() => {
                if (state.rating === appliedState) {
                    state.rating.open = false;
                    renderRating();
                }
            }, 1100);
        }
    } catch (err) {
        appliedState.result = {
            rated: 0,
            notFound: 0,
            errors: 1,
            details: [{ name: "—", status: "error", msg: err?.message || String(err) }],
        };
    } finally {
        appliedState.busy = false;
        renderRating();
        await refreshLog();
    }
}

/** Point a gallery whose folder went missing at its new location. */
async function locateGallery(galleryId) {
    if (!galleryId || state.syncBusy) return;
    try {
        const result = await invoke("locate_gallery", { galleryId });
        if (result?.ok) await refreshState();
    } catch (err) {
        state.report = syncErrorReport(err, galleryId);
        renderAll();
    }
}

function locateCurrent() {
    return locateGallery(state.currentGalleryId);
}

async function connect() {
    const result = await invoke("connect");
    if (result?.ok) await refreshState();
}

async function openPicstome() {
    if (state.auth.connected) {
        await invoke("open_galleries_page");
    } else {
        await connect();
    }
}

/* Events */

/**
 * Look for a newer release on GitHub.
 *
 * At startup it runs quietly and at most every 15 days (the backend keeps
 * the throttle). From the Info dialog (`manual`) it always asks GitHub and
 * reports the outcome there, including "you are up to date" and errors.
 */
async function checkForUpdates({ manual = false } = {}) {
    const s = state.strings;
    const status = (text) => {
        if (manual) els.updateStatus.textContent = text;
    };
    if (manual) {
        els.btnCheckUpdates.disabled = true;
        els.btnCheckUpdates.classList.add("busy");
        setLabel(els.btnCheckUpdates, s.checkingUpdates);
        status("");
    }
    try {
        const update = await invoke("check_updates", { force: manual });
        const current = update?.currentVersion || state.config.appVersion || "?";
        if (update?.error) {
            status(fmt(s.updateCheckFailed, { error: update.error }));
            return;
        }
        if (!update?.available || !update.url) {
            status(fmt(s.upToDate, { current }));
            return;
        }
        state.update = update;
        if (manual) state.updateDismissed = null;
        status(
            `${fmt(s.noticeUpdateTitle, { latest: update.latestVersion || "?" })}. ${fmt(
                s.noticeUpdateText,
                { current },
            )}`,
        );
        renderAll();
    } catch (err) {
        // The automatic check is best-effort and must never block startup.
        status(fmt(s.updateCheckFailed, { error: err?.message || String(err) }));
    } finally {
        if (manual) {
            els.btnCheckUpdates.disabled = false;
            els.btnCheckUpdates.classList.remove("busy");
            setLabel(els.btnCheckUpdates, s.checkUpdates);
        }
    }
}

/* Gallery selection */

/**
 * Show a linked gallery and check, with a single `stat`, that its folder is
 * still there. The folder may have been moved, renamed, deleted or be on an
 * unplugged drive since the app started; its notice then offers to locate it.
 */
async function openGallery(galleryId) {
    // A review being applied is not "pending" any more: leave it alone.
    const applying = state.syncBusy && state.syncTarget?.galleryId === state.review?.galleryId;
    if (state.review && state.review.galleryId !== galleryId && !applying) discardReview();
    if (state.currentGalleryId !== galleryId) state.tab = "changes";
    state.currentGalleryId = galleryId;
    if (reportGalleryId(state.report) !== galleryId) state.report = null;
    state.editedResult = null;
    closeGalleryMenu();
    renderAll();
    refreshLog();

    let exists;
    try {
        exists = await invoke("check_gallery_folder", { galleryId });
    } catch {
        return;
    }
    const gallery = state.galleries.find((item) => item.galleryId === galleryId);
    if (!gallery || state.currentGalleryId !== galleryId) return;
    if (gallery.exists !== exists) {
        gallery.exists = exists;
        renderAll();
    }
}

/** Remove the link to a gallery (its local files stay where they are). */
async function unlinkGallery(galleryId) {
    await invoke("unlink_gallery", { galleryId });
    if (state.currentGalleryId === galleryId) state.currentGalleryId = null;
    state.goneGalleries.delete(galleryId);
    delete state.editedProposals[galleryId];
    state.report = null;
    state.coversKey = null;
    await refreshState();
}

/* Account menu */

function closeAccountMenu() {
    hide(els.accountMenu);
    els.accountChip.setAttribute("aria-expanded", "false");
}

function toggleAccountMenu() {
    const open = els.accountMenu.classList.contains("hidden");
    els.accountMenu.classList.toggle("hidden", !open);
    els.accountChip.setAttribute("aria-expanded", String(open));
}

async function init() {
    try {
        setState(await invoke("get_state"));
    } catch (err) {
        console.error("Could not load state:", err);
    }

    await listen("app-state", (event) => setState(event.payload));
    await listen("auth-status", async (event) => {
        const data = event.payload || {};
        if (data.connected) await refreshState();
    });
    await listen("incoming-rate", (event) => {
        openRateLink(event.payload || {});
    });
    await listen("incoming-sync", (event) => {
        const { galleryId, name } = event.payload || {};
        const existing = state.galleries.find(
            (gallery) => gallery.galleryId === galleryId,
        );
        if (existing) {
            // A link from Picstome opens the review; it never applies.
            openGallery(galleryId).then(reviewCurrent);
        } else {
            linkAndReview(galleryId, name);
        }
    });
    await listen("sync-progress", (event) => {
        const progress = event.payload || {};
        // Only the sync this window started drives the bars; see the note on
        // the sync lifecycle for why `syncBusy` is not touched here.
        if (!state.syncBusy || progress.galleryId !== state.syncTarget?.galleryId) {
            return;
        }
        state.progress = progress;
        renderProgress();
    });

    await invoke("frontend_ready");
    checkForUpdates();
}

/* UI bindings */

els.galleryList.addEventListener("click", (event) => {
    const more = event.target.closest(".remote-more");
    if (more) {
        if (!state.remoteGalleries.loading) {
            searchRemoteGalleries(Number(more.dataset.page) || 1, false);
        }
        return;
    }
    if (event.target.closest(".list-toggle")) {
        state.showAllLinked = !state.showAllLinked;
        renderGalleryList();
        return;
    }
    const row = event.target.closest(".gallery-row");
    if (!row) return;
    if (row.dataset.remote === "1") {
        linkAndReview(row.dataset.galleryId, row.dataset.galleryName);
        return;
    }
    openGallery(row.dataset.galleryId);
});

els.btnHome.addEventListener("click", goHome);
els.home.addEventListener("click", (event) => {
    const card = event.target.closest(".home-card");
    if (!card) return;
    if (card.dataset.remote === "1") {
        linkAndReview(card.dataset.galleryId, card.dataset.galleryName);
        return;
    }
    openGallery(card.dataset.galleryId);
});

els.galleryList.addEventListener("dblclick", (event) => {
    const row = event.target.closest(".gallery-row");
    if (!row || row.dataset.remote === "1") return;
    state.currentGalleryId = row.dataset.galleryId;
    renderAll();
    reviewCurrent();
});

// The primary button is the next step: locate a missing folder, else review.
els.btnSync.addEventListener("click", () => {
    const gallery = currentGallery();
    if (gallery && !gallery.exists) locateCurrent();
    else reviewCurrent();
});

els.activityPill.addEventListener("click", () => {
    const target = state.syncTarget?.galleryId;
    if (!target) return;
    state.tab = "changes";
    if (target !== state.currentGalleryId) openGallery(target);
    else renderAll();
});

/* Sidebar width: dragged by the photographer and remembered (per computer). */
const SIDEBAR_KEY = "picstome.sidebarWidth";
const SIDEBAR_MIN = 220;

function sidebarMax() {
    return Math.max(SIDEBAR_MIN, Math.min(560, Math.round(window.innerWidth * 0.5)));
}

function setSidebarWidth(width, save = false) {
    const clamped = Math.round(Math.min(sidebarMax(), Math.max(SIDEBAR_MIN, width)));
    document.documentElement.style.setProperty("--sidebar-width", `${clamped}px`);
    if (save) {
        try {
            localStorage.setItem(SIDEBAR_KEY, String(clamped));
        } catch {
            // Private storage may be unavailable; the width just is not kept.
        }
    }
}

try {
    const saved = Number(localStorage.getItem(SIDEBAR_KEY));
    if (saved) setSidebarWidth(saved);
} catch {
    // Keep the default width.
}

els.sidebarResizer.addEventListener("pointerdown", (event) => {
    event.preventDefault();
    els.sidebarResizer.setPointerCapture(event.pointerId);
    document.body.classList.add("resizing");
    const move = (e) => setSidebarWidth(e.clientX);
    const up = (e) => {
        setSidebarWidth(e.clientX, true);
        document.body.classList.remove("resizing");
        els.sidebarResizer.removeEventListener("pointermove", move);
        els.sidebarResizer.removeEventListener("pointerup", up);
    };
    els.sidebarResizer.addEventListener("pointermove", move);
    els.sidebarResizer.addEventListener("pointerup", up);
});
els.sidebarResizer.addEventListener("keydown", (event) => {
    const current = parseInt(getComputedStyle(document.documentElement).getPropertyValue("--sidebar-width"), 10) || 286;
    if (event.key === "ArrowLeft") setSidebarWidth(current - 16, true);
    else if (event.key === "ArrowRight") setSidebarWidth(current + 16, true);
    else return;
    event.preventDefault();
});
els.sidebarResizer.addEventListener("dblclick", () => {
    try {
        localStorage.removeItem(SIDEBAR_KEY);
    } catch {
        // Nothing saved.
    }
    document.documentElement.style.removeProperty("--sidebar-width");
});

for (const tab of [els.tabChanges, els.tabHistory]) {
    tab.addEventListener("click", () => {
        state.tab = tab.dataset.tab;
        renderAll();
        if (state.tab === "history") refreshLog();
    });
}

// Notice buttons, in the gallery and on the home page.
for (const container of [els.notices, els.homeAttention]) {
    container.addEventListener("click", (event) => {
        const button = event.target.closest("button[data-action]");
        if (button) {
            if (!button.disabled) runNoticeAction(button.dataset.action, button.dataset.galleryId);
            return;
        }
        const card = event.target.closest(".notice[data-open]");
        if (card) openGallery(card.dataset.open);
    });
    container.addEventListener("keydown", (event) => {
        const card = event.target.closest?.(".notice[data-open]");
        if (card && event.target === card && (event.key === "Enter" || event.key === " ")) {
            event.preventDefault();
            openGallery(card.dataset.open);
        }
    });
}

/* Gallery menu: folder, RAW and unlink, away from the main action. */
function closeGalleryMenu() {
    hide(els.galleryMenu);
    els.btnGalleryMenu.setAttribute("aria-expanded", "false");
}

els.btnGalleryMenu.addEventListener("click", (event) => {
    event.stopPropagation();
    const open = els.galleryMenu.classList.contains("hidden");
    els.galleryMenu.classList.toggle("hidden", !open);
    els.btnGalleryMenu.setAttribute("aria-expanded", String(open));
});
els.galleryMenu.addEventListener("click", (event) => {
    if (event.target.closest("button")) closeGalleryMenu();
});
els.btnMenuOpenFolder.addEventListener("click", () => els.detailPath.click());
els.btnMenuRaw.addEventListener("click", () => els.detailRawMode.click());

els.btnUpdateApp.addEventListener("click", () => {
    closeAccountMenu();
    runNoticeAction("update");
});
els.btnFavoritesList.addEventListener("click", openFavoritesList);
els.favoritesFilter.addEventListener("input", () => {
    state.favorites.query = els.favoritesFilter.value;
    renderFavorites();
});
for (const button of els.favoritesTabButtons) {
    button.addEventListener("click", () => {
        state.favorites.tab = button.dataset.tab;
        renderFavorites();
    });
}
els.btnFavoritesCopy.addEventListener("click", async () => {
    const text = els.favoritesText.value;
    if (!(await copyText(text))) {
        els.favoritesHint.textContent =
            state.strings?.favoritesListCopyFailed || "Could not copy";
        return;
    }
    const original = state.strings?.favoritesListCopy || "Copy";
    els.btnFavoritesCopy.textContent =
        state.strings?.favoritesListCopied || "Copied!";
    setTimeout(() => {
        els.btnFavoritesCopy.textContent = original;
    }, 1600);
});
els.btnClearLog.addEventListener("click", clearLog);

els.btnReviewApply.addEventListener("click", applyReview);
els.btnReviewDiscard.addEventListener("click", discardReview);
els.review.addEventListener("click", (event) => {
    const button = event.target.closest(".review-open-edited");
    if (!button || state.syncBusy) return;
    const galleryId = button.dataset.galleryId;
    if (!galleryId) return;
    state.editedResult = null;
    openGallery(galleryId);
});
els.reviewGroups.addEventListener("change", (event) => {
    const review = state.review;
    const target = event.target;
    if (!review) return;
    if (target.id === "reviewFavouriteStars") {
        review.favouritesStars = Number(target.value) || null;
        renderReview();
    }
});
els.reviewGroups.addEventListener("input", (event) => {
    if (event.target.id === "massDeleteConfirm" && state.review) {
        state.review.massConfirm = event.target.value.trim();
        updateReviewBar();
    }
});
els.reviewGroups.addEventListener("click", (event) => {
    const review = state.review;
    if (!review) return;
    const toggle = event.target.closest("button.review-rows-toggle");
    if (toggle) {
        const key = toggle.dataset.toggle;
        review.open[key] = !review.open[key];
        renderReview();
        // Keep the keyboard on the same group after the redraw.
        els.reviewGroups
            .querySelector(`button.review-rows-toggle[data-toggle="${CSS.escape(key)}"]`)
            ?.focus({ preventScroll: true });
        return;
    }
    const choice = event.target.closest("button.review-choice");
    if (choice) {
        const group = choice.dataset.group;
        const value = choice.dataset.choice;
        const id = choice.dataset.id || "";
        if (id) {
            review.choices[group][id] = value;
        } else {
            // "Set all" skips rows that do not offer this choice, like
            // "Trash with its RAW" on a photo without a RAW.
            for (const rowId of Object.keys(review.choices[group] || {})) {
                const allowed = els.reviewGroups.querySelector(
                    `button.review-choice[data-group="${CSS.escape(group)}"]` +
                        `[data-id="${CSS.escape(rowId)}"][data-choice="${CSS.escape(value)}"]`,
                );
                if (allowed) review.choices[group][rowId] = value;
            }
        }
        renderReview();
        // Keep the keyboard on the button that was just pressed.
        els.reviewGroups
            .querySelector(
                `button.review-choice[data-group="${CSS.escape(group)}"]` +
                    `[data-choice="${CSS.escape(value)}"]` +
                    (id ? `[data-id="${CSS.escape(id)}"]` : ".review-all"),
            )
            ?.focus({ preventScroll: true });
        return;
    }
    const expand = event.target.closest("[data-expand]");
    if (expand) {
        review.expanded[expand.dataset.expand] = true;
        renderReview();
        return;
    }
    if (event.target.closest("[data-raw-choose]")) offerRawDecision(review.plan, true);
});
els.btnReviewToggleAll.addEventListener("click", () => {
    const s = state.strings;
    const review = state.review;
    if (!s || !review) return;
    const groups = reviewGroups(review, s).filter((group) => group.items.length > 0);
    const allOpen = groups.length > 0 && groups.every((group) => review.open[group.key]);
    for (const group of groups) review.open[group.key] = !allOpen;
    renderReview();
    els.btnReviewToggleAll.focus({ preventScroll: true });
});
els.btnIdleSync.addEventListener("click", () => {
    const gallery = currentGallery();
    if (gallery && !gallery.exists) {
        locateCurrent();
    } else {
        reviewCurrent();
    }
});
els.btnAddGallery.addEventListener("click", openPicstome);
els.btnConnect.addEventListener("click", openPicstome);
els.btnConnectWelcome.addEventListener("click", openPicstome);
els.btnDemo.addEventListener("click", () => linkAndReview("G123", "MiBoda"));
els.btnDemoWelcome.addEventListener("click", () => linkAndReview("G123", "MiBoda"));

els.accountChip.addEventListener("click", (event) => {
    event.stopPropagation();
    toggleAccountMenu();
});

els.btnOpenProfile.addEventListener("click", async () => {
    closeAccountMenu();
    await invoke("open_account_profile");
});

els.btnLogout.addEventListener("click", async () => {
    closeAccountMenu();
    const s = state.strings;
    const confirmed = await askConfirm({
        title: s.confirmLogoutTitle,
        message: s.confirmLogoutMessage,
        confirmLabel: s.logout,
    });
    if (!confirmed) return;
    await invoke("logout");
    await refreshState();
});

// Any click outside a menu closes it.
document.addEventListener("click", (event) => {
    if (!event.target.closest(".account-wrap")) closeAccountMenu();
    if (!event.target.closest(".gallery-menu-wrap")) closeGalleryMenu();
});

els.detailRawMode.addEventListener("click", async () => {
    const gallery = currentGallery();
    if (!gallery || state.syncBusy) return;
    const s = state.strings;
    const mode = await askRawMode({ title: s.rawChangeTitle, message: s.rawChangeMessage });
    if (!mode || mode === gallery.rawMode) return;
    try {
        await invoke("set_gallery_raw_mode", { galleryId: gallery.galleryId, mode });
        await refreshState();
    } catch (err) {
        state.report = syncErrorReport(err);
        renderAll();
    }
});

els.btnCheckUpdates.addEventListener("click", () => checkForUpdates({ manual: true }));

async function toggleTestMode() {
    const testMode = state.config.apiKind === "development";
    const s = state.strings;
    const confirmed = await askConfirm({
        title: testMode ? s.disableTestModeTitle : s.enableTestModeTitle,
        message: testMode ? s.disableTestModeMessage : s.enableTestModeMessage,
        confirmLabel: testMode ? s.disableTestModeAction : s.enableTestModeAction,
        danger: false,
    });
    if (!confirmed) return;
    try {
        await invoke("set_test_mode", { enabled: !testMode });
        hide(els.infoModal);
        await refreshState();
    } catch (err) {
        els.testModeHint.textContent = err?.message || String(err);
    }
}

els.btnInfo.addEventListener("click", () => {
    closeAccountMenu();
    els.updateStatus.textContent = "";
    show(els.infoModal);
});

/* Hidden test mode: three clicks on the version within a second. */
const TEST_MODE_CLICKS = 3;
const TEST_MODE_WINDOW_MS = 1000;
let versionClicks = [];
els.infoVersion.addEventListener("click", () => {
    const now = Date.now();
    versionClicks = [...versionClicks, now].filter((at) => now - at < TEST_MODE_WINDOW_MS);
    if (versionClicks.length < TEST_MODE_CLICKS) return;
    versionClicks = [];
    toggleTestMode();
});
els.btnTestMode.addEventListener("click", toggleTestMode);

els.btnChangeFolder.addEventListener("click", async () => {
    if (!state.currentGalleryId || els.btnChangeFolder.disabled) return;
    const s = state.strings;
    const original = s.changeFolder;
    els.btnChangeFolder.disabled = true;
    setLabel(els.btnChangeFolder, s.choosingFolder || original);
    try {
        const result = await invoke("change_folder", {
            galleryId: state.currentGalleryId,
        });
        if (result.ok) {
            state.report = null;
            await refreshState();
        }
    } catch (err) {
        state.report = syncErrorReport(err);
        renderAll();
    } finally {
        els.btnChangeFolder.disabled = state.syncBusy;
        setLabel(els.btnChangeFolder, state.strings?.changeFolder || original);
    }
});

els.btnOpenWebGallery.addEventListener("click", async () => {
    if (!state.currentGalleryId) return;
    try {
        await invoke("open_gallery_in_picstome", {
            galleryId: state.currentGalleryId,
        });
    } catch (err) {
        state.report = syncErrorReport(err);
        renderAll();
    }
});

els.detailPath.addEventListener("click", async () => {
    if (!state.currentGalleryId || els.detailPath.disabled) return;
    await invoke("open_folder", { galleryId: state.currentGalleryId });
});

/** Ask, then unlink a gallery. Its local files are never touched. */
async function confirmUnlink(galleryId) {
    if (!galleryId || state.syncBusy) return;
    const gallery = state.galleries.find((item) => item.galleryId === galleryId);
    const s = state.strings;
    const confirmed = await askConfirm({
        title: s.confirmUnlinkTitle,
        message: fmt(s.confirmUnlinkMessage, { name: gallery?.name || galleryId }),
        confirmLabel: s.confirmUnlinkAction,
    });
    if (confirmed) await unlinkGallery(galleryId);
}

els.btnUnlink.addEventListener("click", () => confirmUnlink(state.currentGalleryId));

for (const button of els.starButtons) {
    button.addEventListener("click", () => {
        state.rating.value = normalizeRating(button.dataset.rating);
        renderRating();
    });
}

els.btnRatingApply.addEventListener("click", applyRating);
els.btnRatingFolder.addEventListener("click", async () => {
    const folder = await invoke("choose_folder");
    if (folder) {
        state.rating.photosDir = folder;
        state.config.photosDir = folder;
        renderRating();
    }
});

els.btnIncludeIgnored.addEventListener("click", async () => {
    if (!state.currentGalleryId) return;
    const local = state.report?.ignoredLocal?.length || 0;
    const remote = state.report?.ignoredRemote?.length || 0;
    if (local === 0 && remote === 0) return;
    try {
        await invoke("clear_sync_ignores", {
            galleryId: state.currentGalleryId,
        });
    } catch (err) {
        state.report = syncErrorReport(err);
        renderAll();
        return;
    }
    await reviewCurrent();
});


els.btnConfirmOk.addEventListener("click", () => settleConfirm("confirm"));
els.btnConfirmAlt.addEventListener("click", () => settleConfirm("alt"));

els.gallerySearch.addEventListener("input", () => {
    state.galleryQuery = els.gallerySearch.value;
    // New query, new list: start reading it from the top.
    els.galleryList.scrollTop = 0;
    renderGalleryList();
    scheduleRemoteSearch();
});

els.gallerySearch.addEventListener("keydown", (event) => {
    if (event.key === "Enter") {
        const first = filteredGalleries()[0];
        if (first) {
            state.currentGalleryId = first.galleryId;
            state.report = null;
            renderAll();
        } else {
            const remote = remoteGalleries()[0];
            if (remote) linkAndReview(remote.id, remote.name);
        }
    } else if (event.key === "Escape") {
        event.stopPropagation();
        els.gallerySearch.value = "";
        state.galleryQuery = "";
        clearRemoteSearch();
        renderGalleryList();
        els.gallerySearch.blur();
    }
});

/* Modals
 *
 * One table describes every dismissible dialog, topmost first. The close
 * button, a click on the backdrop and Escape all go through the same
 * `close`, and a dialog in the middle of an operation (`busy`) stays open.
 */
const MODALS = [
    {
        backdrop: els.confirmModal,
        buttons: [els.btnConfirmCancel],
        isOpen: () => state.confirm.open,
        close: () => settleConfirm(null),
    },
    {
        backdrop: els.ratingModal,
        buttons: [els.btnRatingCancel, els.btnRatingClose],
        isOpen: () => state.rating.open,
        busy: () => state.rating.busy,
        close: () => {
            state.rating.open = false;
            renderRating();
        },
    },
    {
        backdrop: els.favoritesModal,
        buttons: [els.btnFavoritesClose],
        isOpen: () => state.favorites.open,
        close: closeFavorites,
    },
    {
        backdrop: els.infoModal,
        buttons: [els.btnInfoClose],
        isOpen: () => !els.infoModal.classList.contains("hidden"),
        close: () => hide(els.infoModal),
    },
];

function dismiss(modal) {
    if (modal.busy?.()) return;
    modal.close();
}

for (const modal of MODALS) {
    for (const button of modal.buttons) {
        button.addEventListener("click", () => dismiss(modal));
    }
    modal.backdrop.addEventListener("click", (event) => {
        if (event.target === modal.backdrop) dismiss(modal);
    });
}

document.addEventListener("keydown", (event) => {
    if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "f") {
        event.preventDefault();
        els.gallerySearch.focus();
        els.gallerySearch.select();
        return;
    }
    if (event.key !== "Escape") return;
    if (!els.accountMenu.classList.contains("hidden")) {
        closeAccountMenu();
        return;
    }
    if (!els.galleryMenu.classList.contains("hidden")) {
        closeGalleryMenu();
        return;
    }
    // Close only the topmost dialog, like every desktop app does.
    const top = MODALS.find((modal) => modal.isOpen());
    if (top) {
        event.preventDefault();
        dismiss(top);
    }
});

init();
