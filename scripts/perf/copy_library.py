#!/usr/bin/env python3
"""Copy a Luma library's databases and one track's audio, for `luma-perf`.

    python3 scripts/perf/copy_library.py DESTINATION "Track title" [--source DIR]

`luma-perf` writes to the library it opens: migrations, session state. This
makes the copy it opens instead. Only the named track's audio comes along, so
only that track plays. In the copy, audio output is off and stored API keys
are gone.
"""
import argparse
import shutil
import sqlite3
import sys
from pathlib import Path


def default_source():
    home = Path.home()
    if sys.platform == 'darwin':
        return home / 'Library/Application Support/com.luma.luma'
    return home / '.config/com.luma.luma'


def copy(source, destination, title):
    destination.mkdir(parents=True, exist_ok=False)
    for name in ('luma.db', 'state.db'):
        # SQLite's online backup: consistent while the app has the library open.
        with sqlite3.connect(f'file:{source / name}?mode=ro', uri=True) as live:
            with sqlite3.connect(destination / name) as copied:
                live.backup(copied)
    library = sqlite3.connect(destination / 'luma.db')
    tracks = library.execute(
        'select id, file_path, album_art_path from tracks where title = ?', (title,)
    ).fetchall()
    if not tracks:
        raise SystemExit(f'no track titled {title!r} in {source}')
    (destination / 'tracks/art').mkdir(parents=True)
    for track, audio, art in tracks:
        copied_audio = destination / 'tracks' / Path(audio).name
        shutil.copy2(audio, copied_audio)
        copied_art = None
        if art and Path(art).is_file():
            copied_art = destination / 'tracks/art' / Path(art).name
            shutil.copy2(art, copied_art)
        library.execute(
            'update tracks set file_path = ?, album_art_path = ? where id = ?',
            (str(copied_audio), str(copied_art) if copied_art else None, track),
        )
    library.execute(
        "insert into settings (key, value) values ('audio_output_enabled', 'false') "
        "on conflict (key) do update set value = 'false'"
    )
    library.execute("delete from settings where key like '%api_key%'")
    library.commit()
    print(destination)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument('destination', type=Path)
    parser.add_argument('title')
    parser.add_argument('--source', type=Path, default=default_source())
    args = parser.parse_args()
    copy(args.source.resolve(), args.destination.resolve(), args.title)
