{ pkgs }:
let
  tree = pkgs.runCommand "shelfmpv-test-library" { nativeBuildInputs = [ pkgs.ffmpeg-headless ]; } ''
    # A different length for every file: Plex matches a file it has seen before by its
    # contents, so identical episodes collapse into one item.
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

    # A server discards progress through anything short; Jellyfin's line is five
    # minutes exactly, and a file generated to be five can land either side of it.
    video "movies/Test Movie (2026)/Test Movie (2026).mp4" 360

    for episode in 1 2 3 4 5 6; do
      video "tv/Test Show (2026)/Season 01/Test Show (2026) - S01E0$episode.mp4" $((300 + episode))
    done
    for episode in 1 2; do
      video "tv/Test Show (2026)/Season 02/Test Show (2026) - S02E0$episode.mp4" $((310 + episode))
    done
    subtitle() {
      printf '1\n00:00:00,000 --> %s,000\n%s\n' "''${3:-00:09:00}" "$2" > "$1"
    }
    subtitle "tv/Test Show (2026)/Season 01/Test Show (2026) - S01E06.en.srt" "SIXTH"
    subtitle "tv/Test Show (2026)/Season 02/Test Show (2026) - S02E02.en.srt" "EIGHTH"

    # Two audio tracks and two subtitles, each titled: a title is the one thing about a
    # stream that mpv and both servers read back the same way. Noise, and a rate well
    # over the quality ceiling, so asking for that ceiling means a conversion - a test
    # pattern alone compresses to nearly nothing.
    film="movies/Tracks Film (2026)"
    mkdir -p "$film"
    # Cues end inside the film: one that ran past it would make the container's length
    # the film's, and the rate over that looks low enough to play as it is.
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
  rules = [ "C+ /media 0755 root root - ${tree}" ];

  paths = {
    movies = "/media/movies";
    shows = "/media/tv";
    music = "/media/music";
  };

  facts = {
    films = 2;
    movie = {
      title = "Test Movie";
      year = 2026;
    };
    tracks = {
      title = "Tracks Film";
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
      playing = {
        season = 1;
        episode = 6;
      };
      before = 5;
      after = 2;
      total = 8;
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
      playing = 3;
      before = 2;
      after = 1;
      total = 4;
    };
  };
}
