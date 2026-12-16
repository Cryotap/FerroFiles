package io.ferrofiles.app

import android.Manifest
import android.app.Activity
import android.app.AlertDialog
import android.content.ActivityNotFoundException
import android.content.ClipData
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.content.res.ColorStateList
import android.content.res.Configuration
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.Color
import android.graphics.Typeface
import android.graphics.drawable.InsetDrawable
import android.media.ThumbnailUtils
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Environment
import android.os.Handler
import android.os.Looper
import android.provider.DocumentsContract
import android.provider.MediaStore
import android.provider.OpenableColumns
import android.provider.Settings
import android.system.Os
import android.text.Editable
import android.text.InputType
import android.text.TextUtils
import android.text.TextWatcher
import android.text.format.DateUtils
import android.util.LruCache
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.view.WindowInsets
import android.view.WindowManager
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputMethodManager
import android.widget.*
import java.io.File
import java.util.concurrent.Executors
import kotlin.concurrent.thread

/** One line in the list. [key] is a full path, an entry inside an archive, or a name in the bin. */
data class Row(val key: String, val name: String, val dir: Boolean, val size: Long = -1, val time: Long = 0, val note: String = "")

class Entry(val name: String, val dir: Boolean, val size: Long, val encrypted: Boolean)

/** What the list is showing. */
sealed class Screen {
    object Folder : Screen()
    object Bin : Screen()
    class Search(val query: String) : Screen()
    object Space : Screen()
    class Archive(val file: File, val inside: String, val entries: List<Entry>) : Screen()
}

private class Holder(val icon: ImageView, val picture: ImageView, val name: TextView, val detail: TextView)

/** Everything that differs between the two halves of the dual view. */
private class Pane {
    lateinit var folder: File
    var screen: Screen = Screen.Folder
    var all = listOf<Row>()
    var rows = listOf<Row>()
    val selected = LinkedHashSet<String>()
    var generation = 0
    lateinit var box: LinearLayout
    lateinit var label: TextView
    lateinit var list: ListView
    lateinit var empty: TextView
}

/** The screen. All file and archive work is done by the Rust program in libfz.so. */
open class MainActivity : Activity() {
    private lateinit var root: File
    private lateinit var engine: Engine
    private lateinit var bin: File

    private val panes = listOf(Pane(), Pane())
    private var current = panes[0]
    private var dual = false

    // The pane in use. Most of the code only ever deals with this one.
    private var folder: File
        get() = current.folder
        set(value) { current.folder = value }
    private var screen: Screen
        get() = current.screen
        set(value) { current.screen = value }
    private var all: List<Row>
        get() = current.all
        set(value) { current.all = value }
    private val rows: List<Row> get() = current.rows
    private val selected: LinkedHashSet<String> get() = current.selected
    private val empty: TextView get() = current.empty

    private var clip = listOf<String>()
    private var cutting = false
    private var job: Engine.Call? = null
    private var password = ""

    private var sort = "name"
    private var descending = false
    private var hidden = false

    private lateinit var header: TextView
    private lateinit var subheader: TextView
    private lateinit var palette: Palette
    private val chips = mutableListOf<Pair<File?, TextView>>()

    // Set when another app asked us to choose a file for it.
    private var picking = false
    private lateinit var searchBox: EditText
    private lateinit var panesBox: LinearLayout
    private lateinit var status: LinearLayout
    private lateinit var statusText: TextView
    private lateinit var statusBar: ProgressBar
    private lateinit var undoRow: LinearLayout
    private lateinit var actions: LinearLayout

    private val main = Handler(Looper.getMainLooper())

    // The bar that controls the music player.
    private var seeking = false
    private lateinit var playerBar: LinearLayout
    private lateinit var playerName: TextView
    private lateinit var playButton: ImageView
    private lateinit var seek: SeekBar
    private val tick = object : Runnable {
        override fun run() {
            showPlayer()
            main.postDelayed(this, 500)
        }
    }
    private val hideUndo = Runnable { undoRow.visibility = View.GONE }
    private val loader = Executors.newFixedThreadPool(2)
    private val pictures = object : LruCache<String, Bitmap>(12 * 1024 * 1024) {
        override fun sizeOf(key: String, value: Bitmap) = value.byteCount
    }

    private val archive = Regex(""".*\.(fzs|fzx|zip|7z|tar|tar\.gz|tgz|tar\.xz|txz|gz|xz)(\.001)?$""", RegexOption.IGNORE_CASE)
    private val image = Regex(""".*\.(jpg|jpeg|png|webp|gif|bmp|heic)$""", RegexOption.IGNORE_CASE)

    private fun dp(n: Int) = (n * resources.displayMetrics.density).toInt()

    // ------------------------------------------------------------ set up

    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        root = Environment.getExternalStorageDirectory()
        palette = Palette(this)
        picking = intent?.action == Intent.ACTION_GET_CONTENT
        panes[0].folder = state?.getString("folder")?.let(::File) ?: root
        panes[1].folder = state?.getString("folder2")?.let(::File) ?: root
        engine = Engine(applicationInfo.nativeLibraryDir + "/libfz.so", root.path)
        bin = File(root, ".FerroBin")
        val prefs = getSharedPreferences("MainActivity", Context.MODE_PRIVATE)
        sort = prefs.getString("sort", "name") ?: "name"
        descending = prefs.getBoolean("descending", false)
        hidden = prefs.getBoolean("hidden", false)
        dual = !picking && prefs.getBoolean("dual", false)
        setContentView(layout())
        arrange()
        panes.forEach { render(it) }
        askPermission()
        if (state == null) openShared(intent)
    }

    private fun label(value: String = "", size: Float = 14f, color: Int = palette.text, bold: Boolean = false) =
        TextView(this).apply {
            text = value
            textSize = size
            setTextColor(color)
            if (bold) typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
        }

    private fun iconButton(glyph: String, description: String, click: (View) -> Unit) = ImageView(this).apply {
        setImageDrawable(Glyph(glyph, palette.text, dp(24)))
        scaleType = ImageView.ScaleType.CENTER
        contentDescription = tr(description)
        // Arabic and similar languages read right to left, so the arrow turns round too.
        if (glyph == "back" && resources.configuration.layoutDirection == View.LAYOUT_DIRECTION_RTL) scaleX = -1f
        background = pressable(null, dp(24), palette)
        layoutParams = LinearLayout.LayoutParams(dp(48), dp(48))
        setOnClickListener { click(it) }
    }

    /** A rounded button with words on it. */
    private fun pill(value: String, glyph: String?, filled: Boolean, click: (View) -> Unit): TextView =
        label(tr(value), 14f, if (filled) palette.onAccent else palette.text, true).apply {
            gravity = Gravity.CENTER
            maxLines = 1
            setPadding(dp(16), dp(10), dp(16), dp(10))
            background = pressable(rounded(if (filled) palette.accent else palette.surface, dp(22)), dp(22), palette)
            if (glyph != null) {
                setCompoundDrawablesWithIntrinsicBounds(Glyph(glyph, currentTextColor, dp(18)), null, null, null)
                compoundDrawablePadding = dp(8)
            }
            setOnClickListener { click(it) }
        }

    private fun row(vararg views: View) = LinearLayout(this).apply {
        gravity = Gravity.CENTER_VERTICAL
        views.forEach { addView(it) }
    }

    private fun wide() = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)

    private fun card(margin: Int = 12) = LinearLayout.LayoutParams(-1, -2).apply {
        setMargins(dp(margin), dp(4), dp(margin), dp(4))
    }

    private fun tint(bar: ProgressBar) {
        bar.progressTintList = ColorStateList.valueOf(palette.accent)
        bar.indeterminateTintList = ColorStateList.valueOf(palette.accent)
        if (bar is SeekBar) bar.thumbTintList = ColorStateList.valueOf(palette.accent)
    }

    private fun layout(): View {
        header = label("", 20f, palette.text, true).apply {
            maxLines = 1
            ellipsize = TextUtils.TruncateAt.MIDDLE
        }
        subheader = label("", 12f, palette.muted).apply {
            maxLines = 1
            ellipsize = TextUtils.TruncateAt.START
        }
        val titles = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(8), 0, dp(8), 0)
            addView(header)
            addView(subheader)
            setOnClickListener { goToPath() }
        }
        val top = row(iconButton("back", "Up one folder") { up() })
        top.setPadding(dp(4), dp(8), dp(4), dp(4))
        top.addView(titles, wide())
        top.addView(iconButton("search", "Search") { toggleSearch() })
        top.addView(iconButton("more", "More options") { menu(it) })

        searchBox = EditText(this).apply {
            hint = tr("Search")
            textSize = 15f
            setTextColor(palette.text)
            setHintTextColor(palette.muted)
            isSingleLine = true
            imeOptions = EditorInfo.IME_ACTION_SEARCH
            background = rounded(palette.surface, dp(24))
            setPadding(dp(16), dp(12), dp(16), dp(12))
            setCompoundDrawablesWithIntrinsicBounds(Glyph("search", palette.muted, dp(20)), null, null, null)
            compoundDrawablePadding = dp(12)
            visibility = View.GONE
            addTextChangedListener(object : TextWatcher {
                override fun beforeTextChanged(s: CharSequence?, a: Int, b: Int, c: Int) {}
                override fun onTextChanged(s: CharSequence?, a: Int, b: Int, c: Int) {}
                override fun afterTextChanged(s: Editable?) = show(all)
            })
            setOnEditorActionListener { _, _, _ ->
                deepSearch(text.toString().trim())
                true
            }
        }

        // One tap to the places people actually go.
        val places = LinearLayout(this).apply { setPadding(dp(12), dp(4), dp(4), dp(8)) }
        fun place(name: String, glyph: String, dir: File?, click: () -> Unit) {
            val chip = pill(name, glyph, false) { click() }
            chips.add(dir to chip)
            places.addView(chip, LinearLayout.LayoutParams(-2, -2).apply { marginEnd = dp(8) })
        }
        place("Storage", "phone", root) { go(root) }
        for ((name, path, glyph) in listOf(
            Triple("Downloads", "Download", "download"), Triple("Camera", "DCIM", "camera"),
            Triple("Pictures", "Pictures", "image"), Triple("Documents", "Documents", "file"),
            Triple("Music", "Music", "music"), Triple("Movies", "Movies", "film"),
        )) {
            place(name, glyph, File(root, path)) { go(File(root, path)) }
        }
        for (dir in getExternalFilesDirs(null).drop(1).filterNotNull()) {
            val sd = File(dir.path.substringBefore("/Android/"))
            place("SD card", "card", sd) { go(sd) }
        }
        if (!picking) place("Bin", "trash", null) { openBin() }

        panesBox = LinearLayout(this)
        for (pane in panes) panesBox.addView(build(pane))

        statusText = label("", 13f)
        statusBar = ProgressBar(this, null, android.R.attr.progressBarStyleHorizontal).apply { max = 1000 }
        tint(statusBar)
        status = row().apply {
            background = rounded(palette.surface, dp(16))
            setPadding(dp(16), dp(8), dp(8), dp(8))
            val column = LinearLayout(context).apply {
                orientation = LinearLayout.VERTICAL
                addView(statusText)
                addView(statusBar, LinearLayout.LayoutParams(-1, -2))
            }
            addView(column, wide())
            addView(iconButton("close", "Cancel") { job?.cancel() })
            visibility = View.GONE
        }
        undoRow = row().apply {
            background = rounded(palette.surface, dp(16))
            setPadding(dp(16), dp(6), dp(8), dp(6))
            visibility = View.GONE
        }
        actions = LinearLayout(this).apply {
            gravity = Gravity.END or Gravity.CENTER_VERTICAL
            setPadding(dp(8), dp(6), dp(8), dp(8))
        }
        buildPlayer()

        return LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(palette.background)
            // From Android 15 apps draw behind the system bars, so keep clear of them and the keyboard.
            if (Build.VERSION.SDK_INT >= 35) setOnApplyWindowInsetsListener { view, insets ->
                val edge = insets.getInsets(
                    WindowInsets.Type.systemBars() or WindowInsets.Type.displayCutout() or WindowInsets.Type.ime())
                view.setPadding(edge.left, edge.top, edge.right, edge.bottom)
                insets
            }
            addView(top)
            addView(HorizontalScrollView(context).apply {
                isHorizontalScrollBarEnabled = false
                addView(places)
            })
            addView(searchBox, card())
            addView(panesBox, LinearLayout.LayoutParams(-1, 0, 1f))
            addView(status, card())
            addView(undoRow, card())
            addView(playerBar, card(8))
            addView(actions)
        }
    }

    private fun build(pane: Pane): View {
        pane.label = label("", 13f, palette.text, true).apply {
            maxLines = 1
            ellipsize = TextUtils.TruncateAt.START
            setPadding(dp(12), dp(4), dp(12), dp(4))
            setOnClickListener { activate(pane) }
        }
        pane.list = ListView(this).apply {
            divider = null
            selector = pressable(null, dp(16), palette)
            adapter = Files(pane)
            setOnItemClickListener { _, _, i, _ ->
                val r = pane.rows[i]
                activate(pane)
                tap(r)
            }
            setOnItemLongClickListener { _, _, i, _ ->
                val r = pane.rows[i]
                activate(pane)
                toggle(r)
                true
            }
        }
        pane.empty = label("", 15f, palette.muted).apply {
            gravity = Gravity.CENTER
            setPadding(dp(24), dp(24), dp(24), dp(24))
            setOnClickListener { activate(pane) }
        }
        val middle = FrameLayout(this).apply {
            addView(pane.list)
            addView(pane.empty, FrameLayout.LayoutParams(-1, -1))
        }
        pane.list.emptyView = pane.empty
        pane.box = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            addView(pane.label)
            addView(middle, LinearLayout.LayoutParams(-1, 0, 1f))
        }
        return pane.box
    }

    /** Panes sit side by side when the screen is wide, otherwise one above the other. */
    private fun arrange() {
        val wideScreen = resources.configuration.orientation == Configuration.ORIENTATION_LANDSCAPE
        panesBox.orientation = if (wideScreen) LinearLayout.HORIZONTAL else LinearLayout.VERTICAL
        for (pane in panes) {
            pane.box.layoutParams = LinearLayout.LayoutParams(if (wideScreen) 0 else -1, if (wideScreen) -1 else 0, 1f)
        }
        panes[1].box.visibility = if (dual) View.VISIBLE else View.GONE
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        if (Palette(this).dark != palette.dark) recreate() else arrange()
    }

    private fun activate(pane: Pane) {
        if (pane === current) return
        closeSearch()
        val old = current
        current = pane
        render(old)
        render(pane)
    }

    private fun toggleDual() {
        if (dual) activate(panes[0])
        dual = !dual
        arrange()
        save()
        panes.forEach { render(it) }
        refreshAll()
    }

    // ------------------------------------------------------------ permission and lifecycle

    private fun allowed(): Boolean =
        if (Build.VERSION.SDK_INT >= 30) Environment.isExternalStorageManager()
        else checkSelfPermission(Manifest.permission.WRITE_EXTERNAL_STORAGE) == PackageManager.PERMISSION_GRANTED

    private fun askPermission() {
        if (allowed()) return
        if (Build.VERSION.SDK_INT >= 30) {
            AlertDialog.Builder(this)
                .setMessage(tr("FerroFiles is a file manager, so it needs \"All files access\"."))
                .setPositiveButton(tr("Open settings")) { _, _ ->
                    startActivity(Intent(Settings.ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION, Uri.parse("package:$packageName")))
                }
                .setNegativeButton(tr("Not now"), null)
                .show()
        } else {
            requestPermissions(arrayOf(Manifest.permission.WRITE_EXTERNAL_STORAGE), 1)
        }
    }

    override fun onRequestPermissionsResult(code: Int, permissions: Array<out String>, results: IntArray) = refreshAll()

    override fun onResume() {
        super.onResume()
        refreshAll()
        main.post(tick)
    }

    override fun onPause() {
        main.removeCallbacks(tick)
        super.onPause()
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        openShared(intent)
    }

    override fun onSaveInstanceState(out: Bundle) {
        super.onSaveInstanceState(out)
        out.putString("folder", panes[0].folder.path)
        out.putString("folder2", panes[1].folder.path)
    }

    override fun onDestroy() {
        if (isFinishing) job?.cancel()
        loader.shutdownNow()
        super.onDestroy()
    }

    @Deprecated("Deprecated in Java")
    override fun onBackPressed() {
        when {
            selected.isNotEmpty() -> clearSelection()
            searchBox.visibility == View.VISIBLE -> toggleSearch()
            screen != Screen.Folder || folder != root -> up()
            else -> {
                @Suppress("DEPRECATION")
                super.onBackPressed()
            }
        }
    }

    // ------------------------------------------------------------ moving around

    private fun go(dir: File) {
        folder = dir
        screen = Screen.Folder
        selected.clear()
        closeSearch()
        all = emptyList()
        show(all)
        refresh()
    }

    private fun openBin() {
        screen = Screen.Bin
        selected.clear()
        closeSearch()
        all = emptyList()
        show(all)
        refresh()
    }

    private fun up() {
        when (val s = screen) {
            is Screen.Archive ->
                if (s.inside.isEmpty()) go(folder)
                else showArchive(Screen.Archive(s.file, s.inside.substringBeforeLast('/', ""), s.entries))
            is Screen.Folder -> if (folder != root) folder.parentFile?.takeIf { it.path != "/storage" }?.let(::go) ?: go(root)
            else -> go(folder)
        }
    }

    private fun goToPath() {
        val path = field("Folder", folder.path)
        form("Go to folder", "Go", listOf(path)) { go(File(path.text.toString().trim())) }
    }

    private fun refreshAll() {
        refresh(panes[0])
        if (dual) refresh(panes[1])
    }

    /** Read a pane's folder or bin again. Search results and sizes stay as they are. */
    private fun refresh(pane: Pane = current) {
        val wanted = pane.screen
        if (wanted != Screen.Folder && wanted != Screen.Bin) return render(pane)
        val mine = ++pane.generation
        val dir = pane.folder
        val args = if (wanted == Screen.Bin) listOf("bin", "--bin", bin.path)
        else buildList {
            add("ls")
            add("--sort"); add(sort)
            if (descending) add("--desc")
            if (hidden) add("--hidden")
            add("--"); add(dir.path)
        }
        thread {
            val out = engine.run(args)
            val found = if (wanted == Screen.Bin) binRows(out.text) else fileRows(out.text, dir)
            main.post {
                if (mine != pane.generation || pane.screen != wanted) return@post
                pane.all = found
                pane.selected.retainAll(found.map { it.key }.toSet())
                pane.empty.text = when {
                    !allowed() -> tr("No storage access yet")
                    out.code != 0 -> out.error
                    wanted == Screen.Bin -> tr("The bin is empty")
                    else -> tr("This folder is empty")
                }
                show(found, pane)
            }
        }
    }

    private fun records(text: String) = text.split('\u0000').filter { it.isNotEmpty() }

    /** Lines from `fz ls`, `du` and `search`. With [dir] null the last column is a full path. */
    private fun fileRows(text: String, dir: File?) = records(text).mapNotNull {
        val p = it.split('\t', limit = 4)
        if (p.size < 4) return@mapNotNull null
        val file = if (dir != null) File(dir, p[3]) else File(p[3])
        Row(file.path, file.name, p[0] == "d", p[1].toLongOrNull() ?: 0, p[2].toLongOrNull() ?: 0,
            if (dir == null) file.parent?.removePrefix(root.path)?.ifEmpty { "/" } ?: "" else "")
    }

    private fun binRows(text: String) = records(text).mapNotNull {
        val p = it.split('\t', limit = 2)
        if (p.size < 2) null else Row(p[0], File(p[1]).name, false, note = tr("was in %s", File(p[1]).parent.orEmpty()))
    }

    private fun show(from: List<Row>, pane: Pane = current) {
        val filter = if (pane === current && searchBox.visibility == View.VISIBLE) searchBox.text.toString().trim() else ""
        val found = if (filter.isEmpty()) from else from.filter { it.name.contains(filter, ignoreCase = true) }
        pane.rows = if (picking) found.filter { it.dir || wanted(it.name) } else found
        render(pane)
    }

    private fun describe(pane: Pane): String = when (val s = pane.screen) {
        is Screen.Folder -> if (pane.folder == root) tr("Storage") else pane.folder.name
        is Screen.Bin -> tr("Bin")
        is Screen.Search -> "\"${s.query}\""
        is Screen.Space -> tr("Space used")
        is Screen.Archive -> if (s.inside.isEmpty()) s.file.name else s.inside.substringAfterLast('/')
    }

    /** The smaller line under the title. */
    private fun where(pane: Pane): String = when (val s = pane.screen) {
        is Screen.Folder -> tr("%d items", pane.rows.size) +
            if (pane.folder == root) "" else "  ·  " + pane.folder.path.removePrefix(root.path + "/")
        is Screen.Bin -> tr("%d items", pane.rows.size)
        is Screen.Search -> tr("%d found in %s", pane.rows.size, pane.folder.name)
        is Screen.Space -> tr("in %s, largest first", pane.folder.name)
        is Screen.Archive -> tr("Inside %s", s.file.name)
    }

    private fun render(pane: Pane = current) {
        (pane.list.adapter as BaseAdapter).notifyDataSetChanged()
        pane.label.text = describe(pane)
        pane.label.visibility = if (dual) View.VISIBLE else View.GONE
        pane.label.background = if (pane === current) rounded(palette.soft, dp(10)) else null
        if (pane !== current) return
        header.text = if (picking) tr("Choose a file") else describe(pane)
        subheader.text = if (picking) describe(pane) else where(pane)
        for ((dir, chip) in chips) {
            val here = if (dir == null) pane.screen == Screen.Bin else pane.screen == Screen.Folder && pane.folder == dir
            chip.background = pressable(rounded(if (here) palette.soft else palette.surface, dp(22)), dp(22), palette)
        }
        bottomBar()
    }

    // ------------------------------------------------------------ the list

    private inner class Files(private val pane: Pane) : BaseAdapter() {
        override fun getCount() = pane.rows.size
        override fun getItem(i: Int) = pane.rows[i]
        override fun getItemId(i: Int) = i.toLong()

        override fun getView(i: Int, old: View?, parent: ViewGroup): View {
            val view = old ?: newRow()
            val h = view.tag as Holder
            val r = pane.rows[i]
            val ticked = r.key in pane.selected
            view.background = if (ticked) InsetDrawable(rounded(palette.soft, dp(16)), dp(8), dp(2), dp(8), dp(2)) else null
            // A new background can replace the padding, so set it again.
            view.setPadding(dp(16), dp(8), dp(16), dp(8))
            h.name.text = r.name
            val detail = mutableListOf<String>()
            if (r.size >= 0 && (!r.dir || pane.screen == Screen.Space)) detail += size(r.size)
            if (r.time > 0) detail += DateUtils.formatDateTime(this@MainActivity, r.time * 1000,
                DateUtils.FORMAT_SHOW_DATE or DateUtils.FORMAT_ABBREV_MONTH)
            if (r.note.isNotEmpty()) detail += r.note
            h.detail.text = detail.joinToString("  ·  ")
            h.detail.visibility = if (detail.isEmpty()) View.GONE else View.VISIBLE
            val (glyph, color) = when {
                r.dir -> "folder" to palette.folder
                archive.matches(r.name) -> "archive" to palette.archive
                image.matches(r.name) -> "image" to palette.image
                isVideo(r.name) -> "video" to palette.video
                isAudio(r.name) -> "music" to palette.audio
                r.name.endsWith(".apk", true) -> "package" to palette.app
                else -> "file" to palette.muted
            }
            h.icon.setImageDrawable(if (ticked) Glyph("check", palette.onAccent, dp(22)) else Glyph(glyph, color, dp(22)))
            // The tile behind the icon is a faint wash of its colour.
            h.icon.background = rounded(if (ticked) palette.accent else (color and 0x00FFFFFF) or 0x22000000, dp(14))
            h.icon.visibility = View.VISIBLE
            h.picture.visibility = View.GONE
            h.picture.tag = null
            h.picture.setImageDrawable(null)
            val onDisk = pane.screen !is Screen.Archive && pane.screen != Screen.Bin
            if (!ticked && !r.dir && onDisk && (image.matches(r.name) || isVideo(r.name))) thumbnail(r, h)
            // Tapping the icon selects without a long press.
            val select = View.OnClickListener {
                activate(pane)
                toggle(r)
            }
            h.icon.setOnClickListener(select)
            h.picture.setOnClickListener(select)
            return view
        }
    }

    private fun newRow(): View {
        val icon = ImageView(this).apply { scaleType = ImageView.ScaleType.CENTER; isFocusable = false }
        val picture = ImageView(this).apply {
            scaleType = ImageView.ScaleType.CENTER_CROP
            isFocusable = false
            background = rounded(palette.surface, dp(14))
            clipToOutline = true
        }
        val name = label("", 15.5f).apply { maxLines = 2; ellipsize = TextUtils.TruncateAt.MIDDLE }
        val detail = label("", 12.5f, palette.muted).apply { maxLines = 1; ellipsize = TextUtils.TruncateAt.END }
        val box = FrameLayout(this).apply {
            addView(icon, FrameLayout.LayoutParams(-1, -1))
            addView(picture, FrameLayout.LayoutParams(-1, -1))
        }
        val text = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(16), 0, 0, 0)
            addView(name)
            addView(detail)
        }
        return LinearLayout(this).apply {
            gravity = Gravity.CENTER_VERTICAL
            minimumHeight = dp(64)
            addView(box, LinearLayout.LayoutParams(dp(46), dp(46)))
            addView(text, wide())
            tag = Holder(icon, picture, name, detail)
        }
    }

    /** Make a small picture off the main thread. */
    private fun thumbnail(r: Row, h: Holder) {
        val key = "${r.key}:${r.time}"
        h.picture.tag = key
        fun put(b: Bitmap) {
            h.picture.setImageBitmap(b)
            h.picture.visibility = View.VISIBLE
            h.icon.visibility = View.GONE
        }
        pictures.get(key)?.let { return put(it) }
        loader.execute {
            val bitmap = (if (isVideo(r.name)) frame(r.key) else photo(r.key)) ?: return@execute
            pictures.put(key, bitmap)
            main.post { if (h.picture.tag == key) put(bitmap) }
        }
    }

    private fun photo(path: String): Bitmap? {
        val options = BitmapFactory.Options().apply { inJustDecodeBounds = true }
        BitmapFactory.decodeFile(path, options)
        var sample = 1
        while (minOf(options.outWidth, options.outHeight) / (sample * 2) >= dp(46)) sample *= 2
        options.inJustDecodeBounds = false
        options.inSampleSize = sample
        return BitmapFactory.decodeFile(path, options)
    }

    @Suppress("DEPRECATION")
    private fun frame(path: String): Bitmap? =
        ThumbnailUtils.createVideoThumbnail(path, MediaStore.Images.Thumbnails.MICRO_KIND)

    private fun size(n: Long) = when {
        n >= 1L shl 30 -> "%.1f GB".format(n / (1L shl 30).toDouble())
        n >= 1L shl 20 -> "%.1f MB".format(n / (1L shl 20).toDouble())
        n >= 1024 -> "${n / 1024} KB"
        else -> "$n B"
    }

    private fun toggle(r: Row) {
        if (!selected.remove(r.key)) selected.add(r.key)
        render()
    }

    private fun clearSelection() {
        selected.clear()
        render()
    }

    private fun tap(r: Row) {
        if (selected.isNotEmpty()) return toggle(r)
        if (picking && !r.dir) return choose(listOf(File(r.key)))
        when (val s = screen) {
            Screen.Bin -> toggle(r)
            is Screen.Archive ->
                if (r.dir) showArchive(Screen.Archive(s.file, r.key, s.entries))
                else preview(s, r)
            else -> {
                val f = File(r.key)
                when {
                    r.dir -> go(f)
                    archive.matches(f.name) -> openArchive(f)
                    f.name.endsWith(".fzr") -> work("Repairing", listOf("repair", "--", f.path.removeSuffix(".fzr")), report = true)
                    else -> open(f)
                }
            }
        }
    }

    private fun start(intent: Intent) {
        try {
            startActivity(intent)
        } catch (e: ActivityNotFoundException) {
            toast("No app on this phone can open that")
        }
    }

    private fun isAudio(name: String) = ShareProvider.mime(name).startsWith("audio/")

    private fun isVideo(name: String) = ShareProvider.mime(name).startsWith("video/") ||
        name.substringAfterLast('.').lowercase() in setOf("mp4", "mkv", "webm", "3gp", "mov", "m4v", "avi", "ts")

    /** Music and video play here; everything else goes to the app Android picks. */
    private fun open(f: File) {
        val audio = isAudio(f.name)
        if (!audio && !isVideo(f.name)) return openWithApp(f)
        // The others of the same kind in this folder play afterwards.
        val here = if (screen is Screen.Archive) emptyList()
        else rows.filter { !it.dir && if (audio) isAudio(it.name) else isVideo(it.name) }.map { File(it.key) }
        val list = if (f in here) here else listOf(f)
        val at = list.indexOf(f)
        if (audio) PlayerService.start(this, list.map { Track(Uri.fromFile(it), it.name) }, at)
        else VideoActivity.start(this, list, at)
    }

    private fun openWithApp(f: File) = start(Intent(Intent.ACTION_VIEW)
        .setDataAndType(ShareProvider.uri(f), ShareProvider.mime(f.name))
        .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION))

    // ------------------------------------------------------------ choosing a file for another app

    private fun wanted(name: String): Boolean {
        val types = intent.getStringArrayExtra(Intent.EXTRA_MIME_TYPES)?.toList() ?: listOf(intent.type ?: "*/*")
        val mime = ShareProvider.mime(name)
        return types.any { it == "*/*" || it == mime || (it.endsWith("/*") && mime.startsWith(it.dropLast(1))) }
    }

    private fun choose(files: List<File>) {
        val uris = files.filter { it.isFile }.map { ShareProvider.uri(it) }
        if (uris.isEmpty()) return toast("Choose a file rather than a folder")
        val result = Intent().addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        result.data = uris[0]
        result.clipData = ClipData.newRawUri("", uris[0]).apply { uris.drop(1).forEach { addItem(ClipData.Item(it)) } }
        setResult(RESULT_OK, result)
        finish()
    }

    // ------------------------------------------------------------ music

    private fun buildPlayer() {
        playerName = label("", 14f, palette.text, true).apply {
            maxLines = 1
            ellipsize = TextUtils.TruncateAt.MIDDLE
        }
        playButton = iconButton("pause", "Play or pause") {
            PlayerService.current?.toggle()
            showPlayer()
        }
        seek = SeekBar(this).apply {
            setOnSeekBarChangeListener(object : SeekBar.OnSeekBarChangeListener {
                override fun onProgressChanged(bar: SeekBar, position: Int, fromUser: Boolean) {}
                override fun onStartTrackingTouch(bar: SeekBar) {
                    seeking = true
                }
                override fun onStopTrackingTouch(bar: SeekBar) {
                    seeking = false
                    PlayerService.current?.seekTo(bar.progress)
                }
            })
        }
        tint(seek)
        val controls = row()
        controls.addView(playerName, wide())
        controls.addView(iconButton("previous", "Previous") { PlayerService.current?.skip(-1) })
        controls.addView(playButton)
        controls.addView(iconButton("next", "Next") { PlayerService.current?.skip(1) })
        controls.addView(iconButton("close", "Stop") {
            PlayerService.current?.close()
            showPlayer()
        })
        playerBar = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            background = rounded(palette.surface, dp(20))
            setPadding(dp(16), dp(4), dp(4), dp(6))
            addView(controls)
            addView(seek, LinearLayout.LayoutParams(-1, -2))
            visibility = View.GONE
        }
    }

    private fun showPlayer() {
        val music = PlayerService.current
        if (music == null || music.title.isEmpty()) {
            playerBar.visibility = View.GONE
            return
        }
        playerBar.visibility = View.VISIBLE
        playerName.text = music.title
        playButton.setImageDrawable(Glyph(if (music.playing) "pause" else "play", palette.text, dp(24)))
        if (!seeking) {
            seek.max = music.duration
            seek.progress = music.position
        }
    }

    private fun share(files: List<File>) {
        if (files.any { it.isDirectory }) return toast("Compress a folder first, then share the archive")
        val uris = ArrayList(files.map { ShareProvider.uri(it) })
        val types = files.map { ShareProvider.mime(it.name) }.distinct()
        val intent = Intent(if (uris.size == 1) Intent.ACTION_SEND else Intent.ACTION_SEND_MULTIPLE)
            .setType(types.singleOrNull() ?: "*/*")
            .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        if (uris.size == 1) intent.putExtra(Intent.EXTRA_STREAM, uris[0])
        else intent.putParcelableArrayListExtra(Intent.EXTRA_STREAM, uris)
        intent.clipData = ClipData.newRawUri("", uris[0]).apply { uris.drop(1).forEach { addItem(ClipData.Item(it)) } }
        start(Intent.createChooser(intent, tr("Share")))
    }

    // ------------------------------------------------------------ bottom bar and menus

    private fun bottomBar() {
        actions.removeAllViews()
        /** An icon with a word under it, sharing the width with its neighbours. */
        fun add(name: String, glyph: String, click: (View) -> Unit) {
            val item = label(tr(name), 11.5f, palette.text).apply {
                gravity = Gravity.CENTER_HORIZONTAL
                maxLines = 1
                setCompoundDrawablesWithIntrinsicBounds(null, Glyph(glyph, palette.text, dp(22)), null, null)
                compoundDrawablePadding = dp(4)
                setPadding(0, dp(8), 0, dp(6))
                background = pressable(null, dp(16), palette)
                setOnClickListener { click(it) }
            }
            actions.addView(item, wide())
        }
        val s = screen
        val chosen = selected.toList()
        when {
            picking -> if (chosen.isNotEmpty()) actions.addView(pill(tr("Choose (%d)", chosen.size), "check", true) {
                if (intent.getBooleanExtra(Intent.EXTRA_ALLOW_MULTIPLE, false) || chosen.size == 1) choose(chosen.map(::File))
                else toast("That app takes one file at a time")
            })
            s == Screen.Bin -> {
                if (chosen.isNotEmpty()) add(tr("Restore (%d)", chosen.size), "restore") {
                    clearSelection()
                    work("Restoring", listOf("restore", "--bin", bin.path, "--") + chosen)
                }
                if (rows.isNotEmpty()) add("Empty bin", "trash") {
                    confirm("Delete everything in the bin for good?", "Empty") {
                        work("Emptying the bin", listOf("bin", "--empty", "--bin", bin.path))
                    }
                }
            }
            s is Screen.Archive -> {
                add(if (chosen.isEmpty()) "Extract all" else tr("Extract (%d)", chosen.size), "extract") { extract(s.file, chosen, s.entries.any { it.encrypted }) }
                if (chosen.isEmpty()) {
                    add("Test", "checked") { archiveTask(s.file, "Testing", listOf("t"), s.entries.any { it.encrypted }) }
                    add("Search inside", "search") { searchInside(s.file, s.entries.any { it.encrypted }) }
                }
            }
            chosen.isNotEmpty() -> {
                val other = panes.first { it !== current }
                if (dual && other.screen == Screen.Folder) {
                    add("Copy across", "copy") { transfer(chosen, other.folder, false) }
                    add("Move across", "forward") { transfer(chosen, other.folder, true) }
                } else {
                    add("Copy", "copy") { hold(chosen, false) }
                    add("Move", "cut") { hold(chosen, true) }
                }
                add("Delete", "trash") { delete(chosen) }
                add("Compress", "archive") { compress(chosen.map(::File)) }
                add("More", "more") { more(it, chosen.map(::File)) }
            }
            clip.isNotEmpty() && s == Screen.Folder -> {
                add(tr(if (cutting) "Move %d here" else "Copy %d here", clip.size), "paste") { paste() }
                add("New folder", "new-folder") { newFolder() }
                add("Cancel", "close") { clip = emptyList(); render() }
            }
            s == Screen.Folder -> actions.addView(pill("New folder", "new-folder", true) { newFolder() })
        }
        actions.visibility = if (actions.childCount == 0) View.GONE else View.VISIBLE
    }

    private fun popup(anchor: View, items: List<Pair<String, () -> Unit>>) {
        val menu = PopupMenu(this, anchor)
        items.forEachIndexed { i, item -> menu.menu.add(0, i, i, tr(item.first)) }
        menu.setOnMenuItemClickListener { items[it.itemId].second(); true }
        menu.show()
    }

    private fun menu(anchor: View) {
        val items = mutableListOf<Pair<String, () -> Unit>>()
        items += "Select all" to { selected.addAll(rows.map { it.key }); render() }
        for (name in listOf("name", "size", "date", "type")) {
            val mark = if (sort == name) (if (descending) " ↓" else " ↑") else ""
            items += (tr("Sort by %s", tr(name)) + mark) to {
                // Choosing the same column again reverses it.
                descending = if (sort == name) !descending else name == "size" || name == "date"
                sort = name
                save()
                refreshAll()
            }
        }
        items += (if (hidden) "Hide hidden files" else "Show hidden files") to { hidden = !hidden; save(); refreshAll() }
        items += (if (dual) "Single pane" else "Dual pane") to { toggleDual() }
        items += "What is using space?" to { analyse() }
        items += "Refresh" to { if (screen == Screen.Folder || screen == Screen.Bin) refreshAll() else go(folder) }
        popup(anchor, items)
    }

    private fun more(anchor: View, files: List<File>) {
        val items = mutableListOf<Pair<String, () -> Unit>>()
        items += "Share" to { share(files) }
        val one = files.singleOrNull()
        if (one != null) {
            if (screen == Screen.Folder) items += "Rename" to { rename(one) }
            if (!one.isDirectory) {
                items += "Open with another app" to { openWithApp(one) }
                items += "Open as archive" to { openArchive(one) }
                items += "Extract here" to { extract(one, emptyList(), false) }
                items += "Add recovery record" to { work("Recovery record", listOf("protect", "--", one.path), report = true) }
                items += "Repair using recovery record" to { work("Repairing", listOf("repair", "--", one.path), report = true) }
                items += "SHA-256" to { work("SHA-256", listOf("hash", "--", one.path), report = true) }
            }
            items += "Show in its folder" to { one.parentFile?.let(::go) ?: Unit }
        }
        items += "Delete permanently" to { deleteForGood(files.map { it.path }) }
        popup(anchor, items)
    }

    private fun save() {
        getSharedPreferences("MainActivity", Context.MODE_PRIVATE).edit()
            .putString("sort", sort).putBoolean("descending", descending).putBoolean("hidden", hidden).putBoolean("dual", dual).apply()
    }

    // ------------------------------------------------------------ search and space

    private fun toggleSearch() {
        if (searchBox.visibility == View.VISIBLE) {
            closeSearch()
            if (screen is Screen.Search) go(folder) else show(all)
        } else {
            searchBox.visibility = View.VISIBLE
            searchBox.requestFocus()
            (getSystemService(Context.INPUT_METHOD_SERVICE) as InputMethodManager).showSoftInput(searchBox, 0)
        }
    }

    private fun closeSearch() {
        if (searchBox.visibility != View.VISIBLE) return
        searchBox.visibility = View.GONE
        searchBox.setText("")
        (getSystemService(Context.INPUT_METHOD_SERVICE) as InputMethodManager).hideSoftInputFromWindow(searchBox.windowToken, 0)
    }

    private fun deepSearch(query: String) {
        if (query.isEmpty()) return
        val pane = current
        val dir = folder
        val args = mutableListOf("search")
        if (hidden) args += "--hidden"
        args += listOf("--", dir.path, query)
        work("Searching", args) { out ->
            closeSearch()
            activate(pane)
            folder = dir
            results(Screen.Search(query), fileRows(out.text, null))
        }
    }

    private fun analyse() {
        val pane = current
        val dir = folder
        work("Adding up sizes", listOf("du", "--", dir.path)) { out ->
            activate(pane)
            folder = dir
            results(Screen.Space, fileRows(out.text, dir))
        }
    }

    private fun results(to: Screen, found: List<Row>) {
        screen = to
        current.generation++
        selected.clear()
        all = found
        empty.text = tr("Nothing found")
        show(all)
    }

    // ------------------------------------------------------------ file operations

    private fun hold(paths: List<String>, cut: Boolean) {
        clip = paths
        cutting = cut
        selected.clear()
        toast("Now open the destination folder")
        render()
    }

    private fun paste() {
        val cut = cutting
        transfer(clip, folder, cut) { out -> if (cut && out.code == 0) clip = emptyList() }
    }

    private fun transfer(sources: List<String>, dest: File, cut: Boolean, then: (Engine.Output) -> Unit = {}) {
        selected.clear()
        work(if (cut) "Moving" else "Copying", listOf(if (cut) "mv" else "cp", "--") + sources + dest.path, then = then)
    }

    private fun delete(paths: List<String>) {
        selected.clear()
        work("Moving to the bin", listOf("trash", "--bin", bin.path, "--") + paths, quiet = true) { out ->
            if (out.code == 0) {
                val names = records(out.text)
                offerUndo(tr("%d moved to the bin", names.size)) { work("Restoring", listOf("restore", "--bin", bin.path, "--") + names) }
                leaveResults()
            } else {
                message("Could not delete", out.error)
            }
        }
    }

    private fun deleteForGood(paths: List<String>) {
        confirm(tr("Delete %d item(s) permanently? This cannot be undone.", paths.size), "Delete") {
            selected.clear()
            work("Deleting", listOf("rm", "--") + paths) { leaveResults() }
        }
    }

    /** After a change, old search results or sizes would be wrong. */
    private fun leaveResults() {
        if (screen is Screen.Search || screen == Screen.Space) go(folder)
    }

    private fun offerUndo(text: String, undo: () -> Unit) {
        undoRow.removeAllViews()
        undoRow.addView(label(text, 14f), wide())
        undoRow.addView(pill("Undo", null, true) { undoRow.visibility = View.GONE; undo() })
        undoRow.visibility = View.VISIBLE
        main.removeCallbacks(hideUndo)
        main.postDelayed(hideUndo, 8_000)
    }

    private fun newFolder() {
        val name = field("Folder name")
        form("New folder", "Create", listOf(name)) {
            work("Creating folder", listOf("mkdir", "--", folder.path, name.text.toString()))
        }
    }

    private fun rename(f: File) {
        val name = field("New name", f.name)
        form("Rename", "Rename", listOf(name)) {
            selected.clear()
            work("Renaming", listOf("rename", "--", f.path, name.text.toString()))
        }
    }

    /**
     * Run one long operation with a progress bar and Cancel. Browsing keeps working meanwhile.
     * [then] gets the output of a successful run; with [quiet] it gets failures too.
     */
    private fun work(
        heading: String,
        args: List<String>,
        secret: String = "",
        report: Boolean = false,
        quiet: Boolean = false,
        then: (Engine.Output) -> Unit = {},
    ) {
        if (job != null) return toast("Wait for the current task to finish, or cancel it")
        val call = Engine.Call()
        job = call
        statusText.text = "${tr(heading)}…"
        statusBar.isIndeterminate = true
        status.visibility = View.VISIBLE
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        thread {
            val out = engine.run(args, secret, call) { done, total ->
                main.post {
                    if (job !== call) return@post
                    statusBar.isIndeterminate = total <= 0
                    if (total > 0) {
                        val part = (done * 1000 / total).toInt().coerceIn(0, 1000)
                        statusBar.progress = part
                        statusText.text = "${tr(heading)}… ${part / 10}%"
                    }
                }
            }
            main.post {
                job = null
                status.visibility = View.GONE
                window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
                if (isFinishing) return@post
                refreshAll()
                val detail = listOf(out.text.trim(), out.error).filter { it.isNotEmpty() }.joinToString("\n").take(8_000)
                when {
                    call.cancelled && out.code != 0 -> toast("Cancelled")
                    quiet -> then(out)
                    out.code != 0 -> message(tr("%s did not finish", tr(heading)), detail)
                    else -> {
                        then(out)
                        if (report) message(heading, detail.ifEmpty { "Done" })
                    }
                }
            }
        }
    }

    // ------------------------------------------------------------ archives

    private fun openArchive(f: File) {
        password = ""
        selected.clear()
        closeSearch()
        val pane = current
        work("Opening", listOf("l", "--tsv", "--", f.path)) { out ->
            val entries = out.text.lineSequence().mapNotNull {
                val p = it.split('\t', limit = 4)
                if (p.size < 4) return@mapNotNull null
                val name = p[3].replace('\\', '/').removePrefix("./").trim('/')
                Entry(name, p[0] == "d", p[1].toLongOrNull() ?: 0, p[2] == "1")
            }.filter { it.name.isNotEmpty() }.toList()
            activate(pane)
            f.parentFile?.let { folder = it }
            showArchive(Screen.Archive(f, "", entries))
        }
    }

    /** Show one folder level inside an archive. */
    private fun showArchive(a: Screen.Archive) {
        val prefix = if (a.inside.isEmpty()) "" else a.inside + "/"
        val found = LinkedHashMap<String, Row>()
        for (e in a.entries) {
            if (!e.name.startsWith(prefix)) continue
            val rest = e.name.substring(prefix.length)
            if (rest.isEmpty()) continue
            val first = rest.substringBefore('/')
            val dir = e.dir || rest.contains('/')
            val key = prefix + first
            if (dir) found[key] = Row(key, first, true)
            else found.putIfAbsent(key, Row(key, first, false, e.size, note = if (e.encrypted) tr("Password") else ""))
        }
        screen = a
        current.generation++
        selected.clear()
        all = found.values.sortedWith(compareBy({ !it.dir }, { it.name.lowercase() }))
        empty.text = tr("Nothing in this archive")
        show(all)
    }

    /** Ask for the password only when the archive needs one. */
    private fun withPassword(needed: Boolean, then: (String) -> Unit) {
        if (!needed || password.isNotEmpty()) return then(password)
        val secret = field("Password", secret = true)
        form("Password needed", "OK", listOf(secret)) {
            password = secret.text.toString()
            then(password)
        }
    }

    private fun archiveTask(file: File, heading: String, command: List<String>, encrypted: Boolean) =
        withPassword(encrypted) { secret ->
            work(heading, command + "--" + file.path, secret, report = true) {}
        }

    private fun searchInside(file: File, encrypted: Boolean) {
        val text = field("Text to find")
        form(tr("Search inside %s", file.name), "Search", listOf(text)) {
            withPassword(encrypted) { secret ->
                work("Search results", listOf("find", "--", file.path, text.text.toString()), secret, report = true)
            }
        }
    }

    /** Extract into the archive's own folder. Existing files are kept, never replaced. */
    private fun extract(file: File, names: List<String>, encrypted: Boolean) = withPassword(encrypted) { secret ->
        val dest = file.parentFile ?: root
        selected.clear()
        work("Extracting", listOf("x", "-o", dest.path, "--rename", "--", file.path) + names, secret) { out ->
            go(dest)
            toast(out.text.trim().lineSequence().lastOrNull() ?: "Extracted")
        }
    }

    /** Extract one file to the app's cache and open it. */
    private fun preview(a: Screen.Archive, r: Row) {
        val encrypted = a.entries.any { it.name == r.key && it.encrypted }
        withPassword(encrypted) { secret ->
            val dir = File(cacheDir, "preview").apply { deleteRecursively(); mkdirs() }
            work("Opening", listOf("x", "-o", dir.path, "--", a.file.path, r.key), secret) {
                val f = File(dir, r.key)
                if (f.isFile) open(f) else message("Could not open", "That file could not be extracted")
            }
        }
    }

    private fun compress(files: List<File>) {
        val base = files.singleOrNull()?.let { if (it.isDirectory) it.name else it.nameWithoutExtension } ?: folder.name
        val name = field("Archive name", base.ifEmpty { "archive" })
        val formats = listOf("7z" to "7z (small, opens almost anywhere)", "zip" to "zip (opens everywhere, password)",
            "fzs" to "fzs (fastest, FerroFiles only)", "fzx" to "fzx (smallest, very slow)", "tar.gz" to "tar.gz")
        fun spinner(items: List<String>) = Spinner(this).apply {
            adapter = ArrayAdapter(context, android.R.layout.simple_spinner_dropdown_item, items.map { tr(it) })
        }
        val format = spinner(formats.map { it.second })
        val level = spinner(listOf("Normal", "Fast", "Best"))
        val secret = field("Password (zip only, optional)", secret = true)
        val volume = field("Split size, e.g. 100m (optional)")
        form(tr("Compress %d item(s)", files.size), "Compress", listOf(name, format, level, secret, volume)) {
            val extension = formats[format.selectedItemPosition].first
            if (secret.text.isNotEmpty() && extension != "zip") {
                toast("A password needs the zip format")
                return@form
            }
            val typed = File(name.text.toString().trim()).name.removeSuffix(".$extension").ifEmpty { "archive" }
            var out = File(folder, "$typed.$extension")
            var n = 1
            while (out.exists()) out = File(folder, "$typed (${n++}).$extension")
            val args = mutableListOf("a", "--level", listOf("6", "1", "9")[level.selectedItemPosition])
            if (volume.text.isNotBlank()) args += listOf("--volume", volume.text.toString().trim())
            args += listOf("--", out.path)
            args += files.map { it.path }
            selected.clear()
            work("Compressing", args, secret.text.toString()) { toast(tr("Created %s", out.name)) }
        }
    }

    // ------------------------------------------------------------ opened from another app

    /** Where a file shared by another app really lives, if it is in the phone's shared storage. */
    private fun originalFile(uri: Uri): File? {
        if (!allowed()) return null
        val candidates = mutableListOf<() -> File?>()
        if (uri.authority == "com.android.externalstorage.documents") {
            candidates += {
                val id = DocumentsContract.getDocumentId(uri)
                if (id.startsWith("primary:")) File(root, id.removePrefix("primary:")) else null
            }
        }
        // Many apps pass an open handle to the real file; ask the system for its path.
        candidates += {
            contentResolver.openFileDescriptor(uri, "r")?.use { File(Os.readlink("/proc/self/fd/${it.fd}")) }
        }
        return candidates.firstNotNullOfOrNull { find ->
            try {
                find()?.takeIf { it.path.startsWith(root.path + "/") && it.isFile && it.canRead() }
            } catch (e: Exception) {
                null
            }
        }
    }

    /** A file opened from another app: play music, or open an archive where it lives. */
    private fun openShared(intent: Intent?) {
        val uri = intent?.takeIf { it.action == Intent.ACTION_VIEW }?.data ?: return
        val type = intent.type ?: contentResolver.getType(uri) ?: ""
        thread {
            try {
                var name = "shared"
                contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use {
                    if (it.moveToFirst()) name = it.getString(0) ?: name
                }
                name = File(name).name
                if (type.startsWith("audio/") || type == "application/ogg") {
                    main.post { PlayerService.start(this, listOf(Track(uri, name)), 0) }
                    return@thread
                }
                var target = originalFile(uri)
                var copied = false
                if (target == null) {
                    val downloads = File(root, "Download/FerroFiles").apply { mkdirs() }
                    var file = File(downloads, name)
                    var n = 1
                    while (file.exists()) file = File(downloads, "${n++}-$name")
                    contentResolver.openInputStream(uri)!!.use { input -> file.outputStream().use { input.copyTo(it) } }
                    target = file
                    copied = true
                }
                val found: File = target ?: return@thread
                main.post {
                    go(found.parentFile ?: root)
                    if (copied) toast("That app hides the file's location, so a copy is in Download/FerroFiles")
                    openArchive(found)
                }
            } catch (e: Exception) {
                main.post { message("Could not open", e.message ?: "unknown error") }
            }
        }
    }

    // ------------------------------------------------------------ dialogs

    private fun toast(text: String) = Toast.makeText(this, tr(text), Toast.LENGTH_LONG).show()

    private fun message(heading: String, text: String) {
        if (!isFinishing) AlertDialog.Builder(this).setTitle(tr(heading)).setMessage(tr(text)).setPositiveButton(tr("OK"), null).show()
    }

    private fun confirm(question: String, ok: String, then: () -> Unit) {
        AlertDialog.Builder(this).setMessage(tr(question))
            .setPositiveButton(tr(ok)) { _, _ -> then() }
            .setNegativeButton(tr("Cancel"), null).show()
    }

    private fun field(caption: String, value: String = "", secret: Boolean = false) = EditText(this).apply {
        hint = tr(caption)
        setText(value)
        inputType = InputType.TYPE_CLASS_TEXT or
            if (secret) InputType.TYPE_TEXT_VARIATION_PASSWORD else InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
    }

    private fun form(heading: String, ok: String, views: List<View>, done: () -> Unit) {
        val box = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(20), dp(8), dp(20), 0)
            views.forEach { addView(it) }
        }
        AlertDialog.Builder(this).setTitle(tr(heading)).setView(ScrollView(this).apply { addView(box) })
            .setPositiveButton(tr(ok)) { _, _ -> done() }
            .setNegativeButton(tr("Cancel"), null).show()
    }
}

/**
 * The same screen, opened by another app that wants a file. It is a separate activity
 * so that the answer goes back to whoever asked.
 */
class PickerActivity : MainActivity()
