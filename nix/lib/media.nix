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
  tree = pkgs.runCommand "shelfmpv-test-library" { nativeBuildInputs = [ pkgs.ffmpeg-headless ]; } ''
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
    # A subtitle file beside two of the episodes but not the one between them, so walking
    # the queue shows each file with its own subtitle, and one with none - which is how a
    # subtitle handed to the first file and never taken away would show itself.
    # One line, up on screen until the end given or the end of any episode.
    subtitle() {
      printf '1\n00:00:00,000 --> %s,000\n%s\n' "''${3:-00:09:00}" "$2" > "$1"
    }
    subtitle "tv/Test Show (2026)/Season 01/Test Show (2026) - S01E06.en.srt" "SIXTH"
    subtitle "tv/Test Show (2026)/Season 02/Test Show (2026) - S02E02.en.srt" "EIGHTH"

    # A film with a choice to make: two audio tracks and two subtitles, each titled, since
    # a title is the one thing about a stream that mpv and both servers all read back the
    # same way. Noise, and a rate well over the lowest quality ceiling, so that asking for
    # that ceiling means a conversion - a test pattern alone compresses to nearly nothing
    # and would be played as it is.
    film="movies/Tracks Film (2026)"
    mkdir -p "$film"
    # Cues that end inside the film: one that ran past it would be the film's length as
    # far as the container is concerned, and spread over that the rate looks low enough
    # to play as it is.
    subtitle english.srt "ENGLISH" 00:02:00
    subtitle french.srt "FRANCAIS" 00:02:00
    ffmpeg -loglevel error \
      -f lavfi -i testsrc=duration=150:size=320x240:rate=10,noise=alls=30:allf=t \
      -f lavfi -i sine=frequency=440:duration=150 \
      -f lavfi -i sine=frequency=1500:duration=150 \
      -i english.srt -i french.srt \
      -map 0 -map 1 -map 2 -map 3 -map 4 -t 150 \
      -pix_fmt yuv420p -c:v mpeg4 -b:v 1500k -c:a aac -b:a 96k -c:s srt \
      -metadata:s:a:0 language=eng -metadata:s:a:0 title=English \
      -metadata:s:a:1 language=fra -metadata:s:a:1 title=French \
      -metadata:s:s:0 language=eng -metadata:s:s:0 "title=English subtitles" \
      -metadata:s:s:1 language=fra -metadata:s:s:1 "title=French subtitles" \
      -disposition:a:0 default -disposition:a:1 0 \
      -disposition:s:0 default -disposition:s:1 0 \
      "$film/Tracks Film (2026).mkv"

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
    # How many films there are, which is what a scan has to find before it is finished.
    films = 2;
    movie = {
      title = "Test Movie";
      year = 2026;
    };
    tracks = {
      title = "Tracks Film";
      # In the order the file holds them, the first of each being its default.
      audio = [
        "English"
        "French"
      ];
      subtitles = [
        "English subtitles"
        "French subtitles"
      ];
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
      # The playing episode and the ones after it, and which have a subtitle file beside
      # them.
      walk = [
        {
          season = 1;
          episode = 6;
          subtitled = true;
        }
        {
          season = 2;
          episode = 1;
          subtitled = false;
        }
        {
          season = 2;
          episode = 2;
          subtitled = true;
        }
      ];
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
