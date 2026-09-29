# A library on disk, laid out the way both Plex and Jellyfin expect to find one.
#
# Neither scanner can reach the internet from a test VM, so everything here has to be
# legible from the path and the tags alone. The naming below is the intersection of what
# the two agree on: a folder per film, `Season 01` under a named show, and an artist
# folder over an album folder over numbered tracks.
#
# The shapes matter more than the content. A film is the only thing with nothing to queue
# after it, a show is the only thing whose queue runs past the end of one season, and an
# album is the only thing queued by its parent rather than by itself - so between the
# three of them every branch of `queue_of` is reachable.
{ pkgs }:
let
  tree = pkgs.runCommand "plexmpv-test-library" { nativeBuildInputs = [ pkgs.ffmpeg-headless ]; } ''
    # Every file is a different length, and that is not decoration. Plex matches a
    # file it has seen before by its contents, so eight episodes generated from the
    # same command collapse into one item however they are named - which looks exactly
    # like a scanner that cannot read the filenames. A second apiece is enough to keep
    # them apart.
    video() {
      mkdir -p "$(dirname "$1")"
      ffmpeg -loglevel error -f lavfi -i testsrc=duration=$2:size=160x120:rate=5 \
        -pix_fmt yuv420p -c:v mpeg4 "$1"
    }

    # Tracks are told apart by pitch for the same reason.
    track() {
      mkdir -p "$(dirname "$1")"
      ffmpeg -loglevel error -f lavfi -i sine=frequency=$4:duration=90 \
        -metadata "artist=Test Artist" -metadata "album_artist=Test Artist" \
        -metadata "album=Test Album" -metadata "title=$2" -metadata "track=$3" \
        -metadata "date=2026" "$1"
    }

    cd $(mktemp -d)

    # Six minutes, because a server discards progress through anything short - which
    # makes a client that reports it correctly look broken. Jellyfin's line is five
    # minutes exactly, and a file generated to be five minutes can land either side of it.
    video "movies/Test Movie (2026)/Test Movie (2026).mp4" 360

    # A show of two seasons, so a queue built from the sixth episode has five episodes
    # before it and has to carry on into a second season to be complete.
    for episode in 1 2 3 4 5 6; do
      video "tv/Test Show (2026)/Season 01/Test Show (2026) - S01E0$episode.mp4" $((300 + episode))
    done
    for episode in 1 2; do
      video "tv/Test Show (2026)/Season 02/Test Show (2026) - S02E0$episode.mp4" $((310 + episode))
    done

    # An album of four tracks, so a queue built from the third has two either side.
    album="music/Test Artist/Test Album (2026)"
    track "$album/01 - One.flac"   One   1 440
    track "$album/02 - Two.flac"   Two   2 494
    track "$album/03 - Three.flac" Three 3 523
    track "$album/04 - Four.flac"  Four  4 587

    mkdir -p $out
    cp -r movies tv music $out/
  '';
in
{
  # Dropped in whole rather than file by file, so adding to the library above needs no
  # matching line here.
  rules = [ "C+ /media 0755 root root - ${tree}" ];

  # Where each kind lives, for whatever call makes a library out of it.
  paths = {
    movies = "/media/movies";
    shows = "/media/tv";
    music = "/media/music";
  };

  # What the assertions are entitled to expect, in the words a test script wants them.
  # Handed to the script as JSON rather than spelled into it twice.
  facts = {
    movie = {
      title = "Test Movie";
      year = 2026;
    };
    show = {
      title = "Test Show";
      # Episode six of eight: five before it, and two of them in the season after.
      playing = {
        season = 1;
        episode = 6;
      };
      before = 5;
      after = 2;
      total = 8;
    };
    album = {
      artist = "Test Artist";
      title = "Test Album";
      # Track three of four: two before it, one after.
      playing = 3;
      before = 2;
      after = 1;
      total = 4;
    };
  };
}
