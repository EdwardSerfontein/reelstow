import 'package:material_ui/material_ui.dart';

import '../app_state.dart';
import '../rust/api/app.dart' as core;
import '../rust/api/types.dart';

/// Sound formats an album can be saved in.
const _formats = <(String, String)>[
  ('a:mp3', 'MP3'),
  ('a:m4a', 'M4A'),
  ('a:flac', 'FLAC'),
  ('a:opus', 'Opus'),
  ('a:wav', 'WAV'),
];

/// The Albums section: find an album, see its songs, download it.
class AlbumsPage extends StatefulWidget {
  const AlbumsPage({super.key, required this.app});

  final AppState app;

  @override
  State<AlbumsPage> createState() => _AlbumsPageState();
}

class _AlbumsPageState extends State<AlbumsPage> {
  static String _format = 'a:mp3';

  final _query = TextEditingController();
  bool _searching = false;
  String? _error;
  List<AlbumFound>? _found;
  AlbumFound? _chosen;
  AlbumDetail? _detail;
  bool _loadingDetail = false;
  String? _detailError;
  int _seq = 0;

  @override
  void dispose() {
    _query.dispose();
    super.dispose();
  }

  Future<void> _search() async {
    final q = _query.text.trim();
    if (q.isEmpty) return;
    setState(() {
      _searching = true;
      _error = null;
    });
    try {
      final found = await core.findAlbums(query: q);
      if (!mounted) return;
      setState(() {
        _found = found;
        _chosen = null;
        _detail = null;
      });
      if (found.isNotEmpty) _choose(found.first);
    } catch (e) {
      if (mounted) setState(() => _error = _clean(e));
    } finally {
      if (mounted) setState(() => _searching = false);
    }
  }

  Future<void> _choose(AlbumFound a) async {
    final seq = ++_seq;
    setState(() {
      _chosen = a;
      _detail = null;
      _detailError = null;
      _loadingDetail = true;
    });
    try {
      final d = await core.albumTracks(id: a.id);
      if (mounted && seq == _seq) setState(() => _detail = d);
    } catch (e) {
      if (mounted && seq == _seq) setState(() => _detailError = _clean(e));
    } finally {
      if (mounted && seq == _seq) setState(() => _loadingDetail = false);
    }
  }

  Future<void> _download(AlbumDetail d) async {
    final label = _formats.firstWhere((f) => f.$1 == _format).$2;
    try {
      await core.downloadAlbum(album: d, presetKey: _format, presetLabel: label);
      if (!mounted) return;
      ScaffoldMessenger.of(context).showSnackBar(SnackBar(
        content: Text('Added "${d.title}" to Downloads'),
        action: SnackBarAction(
          label: 'Show',
          onPressed: () => widget.app.setSection(AppSection.downloads),
        ),
      ));
    } catch (e) {
      if (!mounted) return;
      ScaffoldMessenger.of(context)
          .showSnackBar(SnackBar(content: Text(_clean(e))));
    }
  }

  static String _clean(Object e) {
    final s = e.toString();
    return s.startsWith('AnyhowException(') && s.endsWith(')')
        ? s.substring(16, s.length - 1).split('\n').first
        : s;
  }

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        Padding(
          padding: const EdgeInsets.fromLTRB(16, 12, 16, 8),
          child: Row(
            children: [
              Expanded(
                child: TextField(
                  controller: _query,
                  autofocus: true,
                  textInputAction: TextInputAction.search,
                  onSubmitted: (_) => _search(),
                  decoration: InputDecoration(
                    prefixIcon: const Icon(Icons.album_outlined),
                    hintText: 'Search for an album: its name, the artist, or both',
                    border: const OutlineInputBorder(),
                    suffixIcon: _query.text.isEmpty
                        ? null
                        : IconButton(
                            tooltip: 'Clear',
                            icon: const Icon(Icons.clear),
                            onPressed: () => setState(() {
                              _query.clear();
                              _found = null;
                              _chosen = null;
                              _detail = null;
                            }),
                          ),
                  ),
                  onChanged: (_) => setState(() {}),
                ),
              ),
              const SizedBox(width: 12),
              FilledButton.icon(
                onPressed: _searching ? null : _search,
                icon: _searching
                    ? const SizedBox(
                        width: 16,
                        height: 16,
                        child: CircularProgressIndicator(strokeWidth: 2))
                    : const Icon(Icons.search),
                label: const Text('Search'),
              ),
            ],
          ),
        ),
        if (_error != null)
          Padding(
            padding: const EdgeInsets.symmetric(horizontal: 16),
            child: Text(_error!, style: TextStyle(color: scheme.error)),
          ),
        const Divider(height: 1),
        Expanded(
          child: _found == null
              ? _intro(scheme)
              : _found!.isEmpty
                  ? const Center(child: Text('No albums found. Try other words.'))
                  : Row(
                      crossAxisAlignment: CrossAxisAlignment.stretch,
                      children: [
                        SizedBox(width: 420, child: _results(scheme)),
                        const VerticalDivider(width: 1),
                        Expanded(child: _detailPane(scheme)),
                      ],
                    ),
        ),
      ],
    );
  }

  Widget _intro(ColorScheme scheme) {
    final text = Theme.of(context).textTheme;
    return Center(
      child: ConstrainedBox(
        constraints: const BoxConstraints(maxWidth: 640),
        child: Padding(
          padding: const EdgeInsets.all(24),
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              Text('Download a whole album', style: text.headlineSmall),
              const SizedBox(height: 12),
              const Text(
                'Search for an album and pick it. Reelstow saves each song in its own file, '
                'named and numbered, with the album\'s tags and cover.',
              ),
              const SizedBox(height: 12),
              const Text('Where the songs come from, in this order:'),
              const SizedBox(height: 6),
              for (final line in const [
                'A YouTube playlist of the album.',
                'The Internet Archive, where people upload albums.',
                'Song by song: a YouTube video, SoundCloud or the Internet Archive.',
                'Last of all, one upload of the whole album, cut into its songs.',
              ])
                Padding(
                  padding: const EdgeInsets.only(left: 8, bottom: 4),
                  child: Row(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: [
                      Icon(Icons.chevron_right, size: 18, color: scheme.primary),
                      const SizedBox(width: 4),
                      Expanded(child: Text(line)),
                    ],
                  ),
                ),
              const SizedBox(height: 12),
              Text(
                'A song only counts when its name and length match the album\'s, so previews, '
                'live takes and covers are left out. When YouTube is blocking downloads, the '
                'other places are used. Songs that can\'t be found are listed, and trying again '
                'later only looks for those.',
                style: TextStyle(color: scheme.onSurfaceVariant),
              ),
            ],
          ),
        ),
      ),
    );
  }

  Widget _cover(String? url, double size) {
    final scheme = Theme.of(context).colorScheme;
    final blank = Container(
      width: size,
      height: size,
      color: scheme.surfaceContainerHighest,
      child: Icon(Icons.album, size: size * 0.5, color: scheme.onSurfaceVariant),
    );
    return ClipRRect(
      borderRadius: BorderRadius.circular(6),
      child: url == null
          ? blank
          : Image.network(url,
              width: size,
              height: size,
              fit: BoxFit.cover,
              errorBuilder: (_, _, _) => blank),
    );
  }

  Widget _results(ColorScheme scheme) {
    return ListView.builder(
      itemCount: _found!.length,
      itemBuilder: (context, i) {
        final a = _found![i];
        final selected = _chosen?.id == a.id;
        return Semantics(
          button: true,
          label: '${a.title} by ${a.artist}',
          child: ListTile(
            selected: selected,
            selectedTileColor: scheme.secondaryContainer.withValues(alpha: 0.5),
            leading: _cover(a.coverUrl, 48),
            title: Text(a.title, maxLines: 2, overflow: TextOverflow.ellipsis),
            subtitle: Text(
              [
                a.artist,
                if (a.year != null) '${a.year}',
                '${a.trackCount} songs',
              ].join(' · '),
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
            ),
            onTap: () => _choose(a),
          ),
        );
      },
    );
  }

  Widget _detailPane(ColorScheme scheme) {
    if (_loadingDetail) {
      return const Center(child: CircularProgressIndicator());
    }
    if (_detailError != null) {
      return Center(
          child: Text(_detailError!, style: TextStyle(color: scheme.error)));
    }
    final d = _detail;
    if (d == null) return const SizedBox.shrink();
    final text = Theme.of(context).textTheme;
    final discs = d.tracks.map((t) => t.disc).fold<int>(1, (a, b) => b > a ? b : a);
    final total = d.tracks.fold<double>(0, (s, t) => s + (t.lengthSecs ?? 0));
    return ListView(
      padding: const EdgeInsets.all(20),
      children: [
        Row(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            _cover(d.coverUrl, 160),
            const SizedBox(width: 20),
            Expanded(
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  SelectableText(d.title, style: text.headlineSmall),
                  const SizedBox(height: 4),
                  Text(d.artist, style: text.titleMedium),
                  const SizedBox(height: 4),
                  Text(
                    [
                      if (d.year != null) '${d.year}',
                      if (d.genre.isNotEmpty) d.genre,
                      '${d.tracks.length} songs',
                      if (total > 0) _clock(total),
                    ].join(' · '),
                    style: TextStyle(color: scheme.onSurfaceVariant),
                  ),
                  const SizedBox(height: 16),
                  Wrap(
                    spacing: 12,
                    runSpacing: 8,
                    crossAxisAlignment: WrapCrossAlignment.center,
                    children: [
                      FilledButton.icon(
                        onPressed: () => _download(d),
                        icon: const Icon(Icons.download),
                        label: const Text('Download album'),
                      ),
                      DropdownButton<String>(
                        value: _format,
                        items: [
                          for (final (k, label) in _formats)
                            DropdownMenuItem(value: k, child: Text(label)),
                        ],
                        onChanged: (v) => setState(() => _format = v ?? _format),
                      ),
                    ],
                  ),
                ],
              ),
            ),
          ],
        ),
        const SizedBox(height: 20),
        for (final t in d.tracks)
          ListTile(
            dense: true,
            leading: SizedBox(
              width: 40,
              child: Text(
                discs > 1 ? '${t.disc}-${t.number}' : '${t.number}',
                textAlign: TextAlign.right,
                style: TextStyle(color: scheme.onSurfaceVariant),
              ),
            ),
            title: Text(t.title),
            subtitle: t.artist.isNotEmpty && t.artist != d.artist ? Text(t.artist) : null,
            trailing: t.lengthSecs == null ? null : Text(_clock(t.lengthSecs!)),
          ),
      ],
    );
  }

  static String _clock(double secs) {
    final t = secs.round();
    final h = t ~/ 3600, m = (t % 3600) ~/ 60, s = t % 60;
    return h > 0
        ? '$h:${m.toString().padLeft(2, '0')}:${s.toString().padLeft(2, '0')}'
        : '$m:${s.toString().padLeft(2, '0')}';
  }
}
