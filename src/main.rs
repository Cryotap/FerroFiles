use ferrozip::archive::{self, CreateOptions, Existing, ExtractOptions, Report};
use ferrozip::{files, progress, recovery, split, util};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const HELP: &str = "FerroFiles command line (fz) - files and archives

  fz ls DIR                list a folder
  fz cp|mv SRC... DIR      copy or move (never replaces)
  fz trash|rm PATH...      move to the bin, or delete for good
  fz bin [--empty]         show or empty the bin
  fz restore NAME...       put back from the bin
  fz search DIR TEXT       find files by name
  fz du DIR                folder sizes, largest first

  fz a OUT INPUT...        create .fzs (fast) .fzx (smallest) .7z .zip .tar .tar.gz .tgz .gz
  fz x ARCHIVE [PATTERN...] extract (fzs fzx zip 7z tar tar.gz tar.xz gz xz)
  fz l ARCHIVE             list contents (--tsv for scripts)
  fz t ARCHIVE             test integrity
  fz find ARCHIVE TEXT     search inside files without extracting
  fz verify ARCHIVE DIR    compare archive with a folder
  fz dupes ARCHIVE         show identical files
  fz convert SRC DST       re-pack into another format
  fz protect FILE          add a recovery record (--percent 10)
  fz repair FILE           rebuild damaged data using FILE.fzr
  fz split FILE SIZE       split into FILE.001, .002 ...
  fz join FILE.001         join volumes
  fz hash FILE...          SHA-256

The graphical app is a separate program: ferrofiles

Options
  -o DIR              extract to DIR (default: current folder)
  --level 0-9         compression level (default 6)
  --threads N         compression threads (default: all cores)
  --volume SIZE       split output, e.g. 100m
  --recovery PCT      add a recovery record after creating
  --exclude PATTERN   leave out matching names (repeatable)
  --force             replace existing output
  --hidden            include dot files
  --bin DIR           bin folder to use
  --progress          report progress on stderr; closing stdin cancels
  --overwrite         replace existing files when extracting
  --rename            keep both when extracting
  --max-size SIZE     extraction size limit (default 64g)
  --                  what follows are names, not options
  --password-stdin    read the password from the first line of input
  -p PASSWORD         password (visible to other users; FZ_PASSWORD is safer)
";

fn size(s: &str) -> util::Result<u64> {
    let s = s.to_ascii_lowercase();
    let s = s.strip_suffix('b').unwrap_or(&s);
    let (n, shift) = match s.chars().last() {
        Some('k') => (&s[..s.len() - 1], 10),
        Some('m') => (&s[..s.len() - 1], 20),
        Some('g') => (&s[..s.len() - 1], 30),
        _ => (s, 0),
    };
    n.parse::<u64>().ok().and_then(|n| n.checked_mul(1 << shift)).ok_or_else(|| util::err("bad size"))
}

fn report(r: &Report, verb: &str) -> bool {
    for s in &r.skipped {
        eprintln!("skipped: {s}");
    }
    for (n, e) in &r.failed {
        eprintln!("FAILED: {n}: {e}");
    }
    println!("{verb}: {} ok, {} skipped, {} failed", r.ok, r.skipped.len(), r.failed.len());
    r.failed.is_empty()
}

fn run(args: Vec<String>) -> util::Result<bool> {
    let mut pos = Vec::new();
    let mut o = CreateOptions::default();
    let mut x = ExtractOptions { dest: PathBuf::from("."), patterns: Vec::new(), existing: Existing::Skip, max_bytes: 64 << 30 };
    let (mut tsv, mut percent, mut with_recovery) = (false, 10u32, false);
    let (mut hidden, mut empty, mut bin, mut sort, mut descending) = (false, false, None::<PathBuf>, files::Sort::Name, false);
    o.password = std::env::var("FZ_PASSWORD").ok().filter(|p| !p.is_empty());
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        // Everything after "--" is a name, even if it looks like an option.
        if a == "--" {
            pos.extend(it.by_ref());
            break;
        }
        let mut val = || it.next().ok_or_else(|| util::err(format!("{a} needs a value")));
        let number = |v: String| v.parse::<u32>().map_err(|_| util::err("expected a number"));
        match a.as_str() {
            "-o" => x.dest = val()?.into(),
            "--level" => o.level = number(val()?)?.min(9) as u8,
            "--threads" => o.threads = number(val()?)?.clamp(1, 64) as usize,
            "--volume" => o.volume = Some(size(&val()?)?),
            "--percent" => percent = number(val()?)?,
            "--recovery" => {
                percent = number(val()?)?;
                with_recovery = true;
            }
            "--exclude" => o.exclude.push(val()?),
            "--force" => o.force = true,
            "--overwrite" => x.existing = Existing::Overwrite,
            "--rename" => x.existing = Existing::Rename,
            "--max-size" => x.max_bytes = size(&val()?)?,
            "-p" => o.password = Some(val()?),
            "--password-stdin" => {
                let mut l = String::new();
                std::io::stdin().lock().read_line(&mut l)?;
                o.password = Some(l.trim_end_matches(['\r', '\n']).to_string()).filter(|p| !p.is_empty());
            }
            "--tsv" => tsv = true,
            "--hidden" => hidden = true,
            "--empty" => empty = true,
            "--bin" => bin = Some(val()?.into()),
            "--desc" => descending = true,
            "--sort" => {
                sort = match val()?.as_str() {
                    "size" => files::Sort::Size,
                    "date" => files::Sort::Date,
                    "type" => files::Sort::Type,
                    _ => files::Sort::Name,
                }
            }
            "-h" | "--help" => pos.insert(0, "help".to_string()),
            _ => pos.push(a),
        }
    }
    let cmd = pos.first().cloned().unwrap_or_default();
    let rest: Vec<String> = pos.into_iter().skip(1).collect();
    let need = |n: usize| if rest.len() >= n { Ok(()) } else { util::bad("missing argument; run `fz help`") };
    let arg = |i: usize| Path::new(&rest[i]);
    let pw = o.password.clone();
    let pw = pw.as_deref();
    let paths = || rest.iter().map(PathBuf::from).collect::<Vec<_>>();
    // Records end in NUL so that any file name is safe to parse.
    let emit = |items: &[files::Item], full: bool| -> util::Result<bool> {
        let mut out = std::io::BufWriter::new(std::io::stdout().lock());
        for i in items {
            let name = if full { i.path.to_string_lossy().into_owned() } else { i.name.clone() };
            write!(out, "{}\t{}\t{}\t{name}\0", if i.dir { "d" } else { "f" }, i.size, i.mtime)?;
        }
        out.flush()?;
        Ok(true)
    };
    let the_bin = || bin.clone().unwrap_or_else(files::default_bin);
    let ok = match cmd.as_str() {
        "ls" => {
            need(1)?;
            let mut items = files::list(arg(0), hidden)?;
            files::sort(&mut items, sort, descending);
            emit(&items, false)?
        }
        "du" => {
            need(1)?;
            emit(&files::sizes(arg(0))?, false)?
        }
        "search" => {
            need(2)?;
            emit(&files::search(arg(0), &rest[1], hidden, 2000)?, true)?
        }
        "cp" | "mv" => {
            need(2)?;
            let mut sources = paths();
            let dest = sources.pop().unwrap_or_default();
            let done = if cmd == "cp" { files::copy(&sources, &dest)? } else { files::move_to(&sources, &dest)? };
            println!("{} item(s) {}", done.len(), if cmd == "cp" { "copied" } else { "moved" });
            true
        }
        "rename" => {
            need(2)?;
            files::rename(arg(0), &rest[1])?;
            true
        }
        "mkdir" => {
            need(2)?;
            files::new_folder(arg(0), &rest[1])?;
            true
        }
        "rm" => {
            need(1)?;
            files::remove(&paths())?;
            true
        }
        "trash" => {
            need(1)?;
            #[cfg(windows)]
            files::recycle(&paths())?;
            #[cfg(not(windows))]
            for n in files::trash(&paths(), &the_bin())? {
                print!("{n}\0");
            }
            true
        }
        "bin" => {
            if empty {
                files::empty_bin(&the_bin())?;
            } else {
                for (name, from) in files::bin_list(&the_bin())? {
                    print!("{name}\t{}\0", from.display());
                }
            }
            true
        }
        "restore" => {
            need(1)?;
            for p in files::restore(&the_bin(), &rest)? {
                println!("restored {}", p.display());
            }
            true
        }
        "a" => {
            need(2)?;
            let inputs: Vec<PathBuf> = rest[1..].iter().map(PathBuf::from).collect();
            let ok = report(&archive::create(arg(0), &inputs, &o)?, "added");
            if with_recovery {
                if o.volume.is_some() {
                    return util::bad("--recovery cannot be combined with --volume; run `fz protect` on each volume");
                }
                println!("recovery record: {}", recovery::protect(arg(0), percent)?.display());
            }
            ok
        }
        "x" => {
            need(1)?;
            x.patterns = rest[1..].to_vec();
            report(&archive::extract(arg(0), pw, &x)?, "extracted")
        }
        "l" => {
            need(1)?;
            let mut out = std::io::stdout().lock();
            let entries = archive::list(arg(0))?;
            for e in &entries {
                let name: String = e.name.chars().map(|c| if c.is_control() { '?' } else { c }).collect();
                if tsv {
                    writeln!(out, "{}\t{}\t{}\t{}", if e.is_dir { "d" } else { "f" }, e.size, e.encrypted as u8, name)?;
                } else {
                    let (y, m, d, h, mi, _) = util::civil(e.mtime);
                    writeln!(out, "{y:04}-{m:02}-{d:02} {h:02}:{mi:02} {:>12} {:<15} {name}", e.size, e.method)?;
                }
            }
            if !tsv {
                let total: u64 = entries.iter().map(|e| e.size).sum();
                writeln!(out, "{} entries, {total} bytes", entries.len())?;
            }
            true
        }
        "t" => {
            need(1)?;
            report(&archive::test(arg(0), pw)?, "tested")
        }
        "find" => {
            need(2)?;
            let (hits, r) = archive::search(arg(0), pw, &rest[1])?;
            hits.iter().for_each(|h| println!("{h}"));
            for (n, e) in &r.failed {
                eprintln!("FAILED: {n}: {e}");
            }
            r.failed.is_empty()
        }
        "verify" => {
            need(2)?;
            report(&archive::verify(arg(0), pw, arg(1))?, "verified")
        }
        "dupes" => {
            need(1)?;
            for (len, names) in archive::duplicates(arg(0), pw)? {
                println!("{len} bytes:\n  {}", names.join("\n  "));
            }
            true
        }
        "convert" => {
            need(2)?;
            // The password opens the source; the new archive uses it only if it is a zip.
            if !rest[1].to_lowercase().ends_with(".zip") {
                o.password = None;
            }
            report(&archive::convert(arg(0), pw, arg(1), &o)?, "converted")
        }
        "protect" => {
            need(1)?;
            println!("wrote {}", recovery::protect(arg(0), percent)?.display());
            true
        }
        "repair" => {
            need(1)?;
            let fixed = PathBuf::from(format!("{}.repaired", rest[0]));
            match recovery::repair(arg(0), &fixed)? {
                0 => println!("no damage found"),
                n => println!("repaired {n} damaged block(s) -> {}", fixed.display()),
            }
            true
        }
        "split" => {
            need(2)?;
            println!("wrote {} volumes", split::split(arg(0), size(&rest[1])?, o.force)?);
            true
        }
        "join" => {
            need(1)?;
            let out = rest[0].strip_suffix(".001").ok_or_else(|| util::err("give the .001 file"))?;
            println!("wrote {out} ({} bytes)", split::join(arg(0), Path::new(out))?);
            true
        }
        "hash" => {
            need(1)?;
            for f in &rest {
                println!("{}  {f}", archive::hash_file(Path::new(f))?);
            }
            true
        }
        "" | "help" => {
            print!("{HELP}");
            true
        }
        other => return util::bad(format!("unknown command '{other}'; run `fz help`")),
    };
    Ok(ok)
}

/// For the Android app: progress lines go to stderr, and closing stdin cancels.
fn with_progress(args: Vec<String>) -> util::Result<bool> {
    use std::sync::atomic::Ordering::Relaxed;
    let p = std::sync::Arc::new(progress::Progress::default());
    let watch = p.clone();
    std::thread::spawn(move || {
        let mut line = String::new();
        let _ = std::io::stdin().lock().read_line(&mut line);
        watch.cancel.store(true, Relaxed);
    });
    let show = p.clone();
    std::thread::spawn(move || loop {
        std::thread::sleep(std::time::Duration::from_millis(150));
        eprintln!("P\t{}\t{}", show.done.load(Relaxed), show.total.load(Relaxed));
    });
    progress::with(p, || run(args))
}

fn main() -> ExitCode {
    let mut args: Vec<String> = std::env::args_os().skip(1).map(|a| a.to_string_lossy().into_owned()).collect();
    let end = args.iter().position(|a| a == "--").unwrap_or(args.len());
    let flag = args[..end].iter().position(|a| a == "--progress");
    let report = flag.is_some();
    if let Some(i) = flag {
        args.remove(i);
    }
    match if report { with_progress(args) } else { run(args) } {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::from(2)
        }
    }
}
