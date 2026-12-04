// The bridge (M11, Phase 4; his choices of 22/11/2026: «Γέφυρα πρώτα», «Στον βοηθό-γέφυρα», «Στην ίδια λίστα»).
// An agent is the owner's way into its own network, for what has no agent of its own: Proxmox servers kept on
// it (their guests, starting and stopping them, their consoles as Portlight screens), and Wake-on-LAN for the
// computers of that network. All of it in the list of computers: a guest that runs the agent shows once, its
// own card with Console and Start next to Connect.

import 'dart:async';
import 'dart:convert';

import 'package:material_ui/material_ui.dart';

import 'native.dart';
import 'tailnet.dart';
import 'thumbnails.dart';
import 'help.dart';
import 'theme.dart';

/// A guest of a Proxmox server.
class ProxmoxGuest {
  const ProxmoxGuest({required this.vmid, required this.name, required this.node, required this.guest, required this.status, this.macs = const []});

  final int vmid;
  final String name;
  final String node;

  /// "qemu" (a VM) or "lxc" (a container).
  final String guest;
  final String status;
  final List<String> macs;

  bool get running => status == 'running';
  bool get isVm => guest == 'qemu';
  String get kind => isVm ? 'VM' : 'Container';
  String get title => name.isEmpty ? '$kind $vmid' : name;

  static ProxmoxGuest? fromJson(Object? j) {
    if (j is! Map) return null;
    final vmid = (j['vmid'] as num?)?.toInt();
    if (vmid == null) return null;
    return ProxmoxGuest(
      vmid: vmid,
      name: '${j['name'] ?? ''}',
      node: '${j['node'] ?? ''}',
      guest: '${j['guest'] ?? 'qemu'}',
      status: '${j['status'] ?? 'unknown'}',
      macs: [for (final m in (j['macs'] as List?) ?? const []) '$m'.toLowerCase()],
    );
  }
}

/// A Proxmox server kept on a bridge.
class ProxmoxServer {
  const ProxmoxServer({required this.bridge, required this.id, required this.address, required this.name,
      required this.tokenId, required this.fingerprint, this.guests = const [], this.error});

  /// The computer it is reached through.
  final Computer bridge;
  final String id;
  final String address;
  final String name;
  final String tokenId;
  final String fingerprint;
  final List<ProxmoxGuest> guests;

  /// Why its guests could not be read this time.
  final String? error;
}

/// A guest, with the server it is on.
typedef GuestOn = ({ProxmoxServer server, ProxmoxGuest guest});

/// A computer without the agent kept on a bridge: its own Remote Desktop (his choice, 23/11/2026: «Στη γέφυρα»).
/// Its password stays on the bridge; the app never has it.
class RemoteComputer {
  const RemoteComputer({required this.bridge, required this.id, required this.kind, required this.address,
      required this.name, required this.username});

  /// The computer it is reached through.
  final Computer bridge;
  final String id;
  final String kind;
  final String address;
  final String name;
  final String username;
}

class Bridges extends ChangeNotifier {
  Bridges(this.core, this.tailnet) {
    _current = this;
    tailnet.addListener(_tailnetChanged);
  }

  static Bridges? _current;

  /// The app's bridges (made when the app starts).
  static Bridges? get current => _current;

  final Core? core;
  final Tailnet tailnet;

  /// The servers, as last listed, each bridge's in turn.
  List<ProxmoxServer> servers = const [];

  /// The computers without the agent, as last listed.
  List<RemoteComputer> remotes = const [];

  /// Why a bridge's list could not be read, by its name.
  Map<String, String> errors = const {};
  bool _listing = false;
  Timer? _poll;
  String _bridgesSeen = '';
  String? _lastShown;

  void start() {
    _poll = Timer.periodic(const Duration(seconds: 20), (_) => list());
  }

  /// The bridges on now.
  List<Computer> get bridges => [for (final c in tailnet.computers) if (c.isBridge) c];

  void _tailnetChanged() {
    // A bridge came or went: its servers at once.
    final seen = bridges.map((c) => c.address).join(',');
    if (seen != _bridgesSeen) {
      _bridgesSeen = seen;
      list();
    }
  }

  /// [request] to the bridge at [address]: its answer's data, or an error with its reason.
  Future<Map<String, dynamic>> request(String address, Map<String, dynamic> request, {Duration within = const Duration(seconds: 90)}) async {
    final c = core;
    if (c == null) throw StateError('The core library is missing.');
    final id = c.bridgeRequest(address, request);
    if (id == null) throw StateError('The request could not be sent.');
    final until = DateTime.now().add(within);
    while (DateTime.now().isBefore(until)) {
      await Future<void>.delayed(const Duration(milliseconds: 120));
      final answer = c.bridgeResult(id);
      if (answer == null) continue;
      if (answer['ok'] != true) throw StateError('${answer['error'] ?? 'The bridge said no.'}');
      return (answer['data'] as Map<String, dynamic>?) ?? const {};
    }
    throw StateError('The bridge did not answer in time.');
  }

  /// Every bridge's servers and their guests.
  Future<void> list() async {
    if (_listing || !tailnet.running) return;
    final all = bridges;
    if (all.isEmpty) {
      if (servers.isNotEmpty || errors.isNotEmpty || remotes.isNotEmpty) {
        servers = const [];
        remotes = const [];
        errors = const {};
        _lastShown = null;
        notifyListeners();
      }
      return;
    }
    _listing = true;
    try {
      final found = <ProxmoxServer>[];
      final computers = <RemoteComputer>[];
      final failed = <String, String>{};
      await Future.wait([
        // Computers without the agent: an older bridge does not know the request, and has none.
        for (final b in all)
          request(b.address, {'op': 'remote_list'}).then((data) {
            for (final r in ((data['computers'] as List?) ?? const []).whereType<Map<String, dynamic>>()) {
              computers.add(RemoteComputer(
                bridge: b,
                id: '${r['id']}',
                kind: '${r['kind'] ?? 'rdp'}',
                address: '${r['address']}',
                name: '${r['name'] ?? r['address']}',
                username: '${r['username'] ?? ''}',
              ));
            }
          }).catchError((Object _) {}),
        for (final b in all)
          request(b.address, {'op': 'proxmox_list'}).then((data) {
            for (final s in ((data['servers'] as List?) ?? const []).whereType<Map<String, dynamic>>()) {
              found.add(ProxmoxServer(
                bridge: b,
                id: '${s['id']}',
                address: '${s['address']}',
                name: '${s['name'] ?? s['address']}',
                tokenId: '${s['token_id'] ?? ''}',
                fingerprint: '${s['fingerprint'] ?? ''}',
                guests: [for (final g in (s['guests'] as List?) ?? const []) ?ProxmoxGuest.fromJson(g)],
                error: s['error'] as String?,
              ));
            }
          }).catchError((Object e) {
            failed[b.name] = '$e'.replaceFirst('Bad state: ', '');
          }),
      ]);
      found.sort((a, b) => a.name != b.name ? a.name.compareTo(b.name) : a.bridge.name.compareTo(b.bridge.name));
      servers = found;
      computers.sort((a, b) => a.name.compareTo(b.name));
      remotes = computers;
      errors = failed;
      // Every 20 s: listeners hear of it only when something shown changed (each word to them draws the window
      // again; 26/11/2026, in VMs without a graphics card that cost much with nothing changing).
      final shown = jsonEncode([
        for (final s in servers)
          [s.bridge.address, s.id, s.address, s.name, s.tokenId, s.fingerprint, s.error,
           for (final g in s.guests) [g.vmid, g.name, g.node, g.guest, g.status, g.macs]],
        for (final r in remotes) [r.bridge.address, r.id, r.kind, r.address, r.name, r.username],
        errors,
      ]);
      if (shown != _lastShown) {
        _lastShown = shown;
        notifyListeners();
      }
    } finally {
      _listing = false;
    }
  }

  /// The Proxmox guest a computer is (one of its network cards is the guest's).
  GuestOn? guestOf(Computer c) {
    final macs = {for (final n in c.nics) n.mac};
    if (macs.isEmpty) return null;
    for (final s in servers) {
      for (final g in s.guests) {
        if (g.macs.any(macs.contains)) return (server: s, guest: g);
      }
    }
    return null;
  }

  /// The guests without an agent of their own (the others show on their computer's card).
  List<ProxmoxGuest> guestsWithoutAgent(ProxmoxServer s) {
    final macs = {for (final c in [...tailnet.computers, ...tailnet.offline]) for (final n in c.nics) n.mac};
    return [for (final g in s.guests) if (!g.macs.any(macs.contains)) g];
  }

  /// Start, shut down, stop or restart a guest; the list again soon after.
  Future<void> power(ProxmoxServer s, ProxmoxGuest g, String action) async {
    await request(s.bridge.address,
        {'op': 'proxmox_power', 'server': s.id, 'node': g.node, 'guest': g.guest, 'vmid': g.vmid, 'action': action});
    for (final after in const [Duration(seconds: 3), Duration(seconds: 10), Duration(seconds: 25)]) {
      Timer(after, list);
    }
    Timer(const Duration(seconds: 25), tailnet.refresh);
  }

  Future<void> forget(ProxmoxServer s) async {
    await request(s.bridge.address, {'op': 'proxmox_remove', 'server': s.id});
    await list();
  }

  /// The bridges that can wake [c]: on one of its networks (else any bridge: it may still reach it).
  List<Computer> wakersOf(Computer c) {
    final all = bridges.where((b) => b.name != c.name).toList();
    final near = all.where((b) => sameNetwork(b.nics, c.nics) || sameNetwork(c.nics, b.nics)).toList();
    return near.isNotEmpty ? near : all;
  }

  /// Wake [c] (Wake-on-LAN, from the bridges of its network): which bridge sent it.
  Future<String> wake(Computer c) async {
    final wakers = wakersOf(c);
    if (wakers.isEmpty) throw StateError('No bridge is on to wake it.');
    if (c.nics.isEmpty) throw StateError('Its network card is not known yet.');
    final sentBy = <String>[];
    Object? lastError;
    for (final b in wakers) {
      for (final n in c.nics) {
        try {
          await request(b.address, {'op': 'wake', 'mac': n.mac});
          if (!sentBy.contains(b.name)) sentBy.add(b.name);
        } on Object catch (e) {
          lastError = e;
        }
      }
    }
    if (sentBy.isEmpty) throw lastError ?? StateError('The wake-up could not be sent.');
    for (final after in const [Duration(seconds: 15), Duration(seconds: 40), Duration(seconds: 90)]) {
      Timer(after, tailnet.refresh);
    }
    return sentBy.join(', ');
  }

  Future<void> forgetRemote(RemoteComputer r) async {
    await request(r.bridge.address, {'op': 'remote_remove', 'computer': r.id});
    await list();
  }

  /// What `pl_session_open` connects to for a computer without the agent: its desktop asked at `screen` (this
  /// device's screen, in its own pixels) when given. A VNC server has no sound to send.
  static String remoteTarget(RemoteComputer r, {Size? screen}) => 'console:${jsonEncode({
        'agent': r.bridge.address,
        'target': {
          'kind': 'remote',
          'computer': r.id,
          if (screen != null) 'width': screen.width.round(),
          if (screen != null) 'height': screen.height.round(),
          if (r.kind == 'vnc') 'sound': false,
        },
      })}';

  /// What `pl_session_open` connects to for a guest's console.
  static String consoleTarget(ProxmoxServer s, ProxmoxGuest g) => 'console:${jsonEncode({
        'agent': s.bridge.address,
        'target': {'kind': 'proxmox', 'server': s.id, 'node': g.node, 'guest': g.guest, 'vmid': g.vmid},
      })}';

  @override
  void dispose() {
    _poll?.cancel();
    tailnet.removeListener(_tailnetChanged);
    super.dispose();
  }
}

/// Words for an error, without Dart's own prefix.
String errorText(Object e) => '$e'.replaceFirst(RegExp(r'^(Bad state|Exception): '), '');

void _say(BuildContext context, String text) {
  ScaffoldMessenger.maybeOf(context)?.showSnackBar(SnackBar(content: Text(text)));
}

/// Start, Shut down… with a question first for the ones that end what runs.
Future<void> guestAction(BuildContext context, Bridges bridges, GuestOn on, String action) async {
  final g = on.guest;
  final (verb, question) = switch (action) {
    'shutdown' => ('Shut down', 'Its system closes as if you chose Shut down in it.'),
    'stop' => ('Stop', 'At once, like pulling the plug: what is not saved is lost.'),
    'reboot' => ('Restart', 'Its system restarts as if you chose Restart in it.'),
    _ => ('Start', ''),
  };
  if (question.isNotEmpty) {
    final yes = await showDialog<bool>(
      context: context,
      builder: (context) => AlertDialog(
        title: Text('$verb ${g.title}?'),
        content: Text(question),
        actions: [
          TextButton(onPressed: () => Navigator.pop(context, false), child: const Text('Cancel')),
          FilledButton(onPressed: () => Navigator.pop(context, true), child: Text(verb)),
        ],
      ),
    );
    if (yes != true || !context.mounted) return;
  }
  _say(context, '${verb == 'Start' ? 'Starting' : verb == 'Stop' ? 'Stopping' : verb == 'Restart' ? 'Restarting' : 'Shutting down'} ${g.title}…');
  try {
    await bridges.power(on.server, g, action);
  } on Object catch (e) {
    if (context.mounted) _say(context, '${g.title}: ${errorText(e)}');
  }
}

Future<void> wakeComputer(BuildContext context, Bridges bridges, Computer c) async {
  _say(context, 'Waking ${c.name}…');
  try {
    final by = await bridges.wake(c);
    if (context.mounted) _say(context, 'Wake-up sent to ${c.name} through $by. It shows here once it is on.');
  } on Object catch (e) {
    if (context.mounted) _say(context, '${c.name}: ${errorText(e)}');
  }
}

/// The menu of a running guest's other actions.
class GuestMenu extends StatelessWidget {
  const GuestMenu({super.key, required this.bridges, required this.on});

  final Bridges bridges;
  final GuestOn on;

  @override
  Widget build(BuildContext context) {
    return PopupMenuButton<String>(
      tooltip: 'More',
      onSelected: (a) => guestAction(context, bridges, on, a),
      itemBuilder: (_) => const [
        PopupMenuItem(value: 'shutdown', child: ListTile(leading: Icon(Icons.power_settings_new), title: Text('Shut down'))),
        PopupMenuItem(value: 'reboot', child: ListTile(leading: Icon(Icons.restart_alt), title: Text('Restart'))),
        PopupMenuItem(value: 'stop', child: ListTile(leading: Icon(Icons.stop_circle_outlined), title: Text('Stop'))),
      ],
    );
  }
}

/// A Proxmox server's part of the list: its name, and the guests without an agent of their own.
class ProxmoxSection extends StatelessWidget {
  const ProxmoxSection({super.key, required this.bridges, required this.server, required this.onConsole});

  final Bridges bridges;
  final ProxmoxServer server;
  final void Function(ProxmoxServer, ProxmoxGuest) onConsole;

  @override
  Widget build(BuildContext context) {
    final text = Theme.of(context).textTheme;
    final scheme = Theme.of(context).colorScheme;
    final s = server;
    final guests = bridges.guestsWithoutAgent(s);
    return Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
      Row(children: [
        Icon(Icons.dns_outlined, size: 20, color: scheme.primary),
        const SizedBox(width: 8),
        Flexible(child: Text('Proxmox · ${s.name}', style: text.titleMedium, overflow: TextOverflow.ellipsis)),
        const SizedBox(width: 8),
        Flexible(
          child: Text('${s.address} · through ${s.bridge.name}',
              style: text.bodySmall?.copyWith(color: scheme.onSurfaceVariant), overflow: TextOverflow.ellipsis),
        ),
        const HelpButton('without-the-agent', section: 'proxmox'),
        PopupMenuButton<String>(
          tooltip: 'This Proxmox server',
          onSelected: (_) => _forget(context),
          itemBuilder: (_) => const [
            PopupMenuItem(value: 'forget', child: ListTile(leading: Icon(Icons.link_off), title: Text('Forget this server'))),
          ],
        ),
      ]),
      const SizedBox(height: 8),
      if (s.error != null)
        Text(s.error!, style: text.bodySmall?.copyWith(color: scheme.error))
      else if (guests.isEmpty)
        Text(s.guests.isEmpty ? 'No guests the token may see.' : 'Its guests with the agent show above.',
            style: text.bodySmall?.copyWith(color: scheme.onSurfaceVariant))
      else
        Wrap(spacing: 16, runSpacing: 16, children: [
          for (final g in guests) _GuestCard(bridges: bridges, on: (server: s, guest: g), onConsole: () => onConsole(s, g)),
        ]),
    ]);
  }

  Future<void> _forget(BuildContext context) async {
    final yes = await showDialog<bool>(
      context: context,
      builder: (context) => AlertDialog(
        title: Text('Forget ${server.name}?'),
        content: Text('${server.bridge.name} forgets this Proxmox server and its token. Its guests stay as they are. '
            'You can add it again at any time.'),
        actions: [
          TextButton(onPressed: () => Navigator.pop(context, false), child: const Text('Cancel')),
          FilledButton(onPressed: () => Navigator.pop(context, true), child: const Text('Forget')),
        ],
      ),
    );
    if (yes != true || !context.mounted) return;
    try {
      await bridges.forget(server);
    } on Object catch (e) {
      if (context.mounted) _say(context, errorText(e));
    }
  }
}

class _GuestCard extends StatelessWidget {
  const _GuestCard({required this.bridges, required this.on, required this.onConsole});

  final Bridges bridges;
  final GuestOn on;
  final VoidCallback onConsole;

  @override
  Widget build(BuildContext context) {
    final text = Theme.of(context).textTheme;
    final scheme = Theme.of(context).colorScheme;
    final g = on.guest;
    return SizedBox(
      width: 280,
      child: Card(
        clipBehavior: Clip.antiAlias,
        child: InkWell(
          onTap: g.running ? onConsole : null,
          child: Padding(
            padding: const EdgeInsets.all(18),
            child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
              // Its console's last picture (M13).
              CardPicture(target: Bridges.consoleTarget(on.server, g)),
              Row(children: [
                Container(
                  padding: const EdgeInsets.all(10),
                  decoration: BoxDecoration(
                      color: g.running ? scheme.secondaryContainer : scheme.surfaceContainerHighest,
                      borderRadius: BorderRadius.circular(12)),
                  child: Icon(g.isVm ? Icons.computer_outlined : Icons.inventory_2_outlined,
                      color: g.running ? scheme.onSecondaryContainer : scheme.onSurfaceVariant),
                ),
                const SizedBox(width: 12),
                Expanded(
                  child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
                    Text(g.title, style: text.titleMedium, overflow: TextOverflow.ellipsis),
                    Text('${g.kind} ${g.vmid} · ${g.node}',
                        style: text.bodySmall?.copyWith(color: scheme.onSurfaceVariant), overflow: TextOverflow.ellipsis),
                  ]),
                ),
              ]),
              const SizedBox(height: 14),
              Row(children: [
                Icon(g.running ? Icons.play_circle_outline : Icons.pause_circle_outline, size: 16,
                    color: g.running ? scheme.primary : scheme.onSurfaceVariant),
                const SizedBox(width: 6),
                Text(g.running ? 'Running' : _status(g.status), style: text.bodySmall),
                const Spacer(),
                if (g.running) GuestMenu(bridges: bridges, on: on),
              ]),
              const SizedBox(height: 8),
              Align(
                alignment: Alignment.centerRight,
                child: g.running
                    ? FilledButton.tonalIcon(onPressed: onConsole, icon: const Icon(Icons.terminal), label: const Text('Console'))
                    : FilledButton.tonalIcon(
                        onPressed: () => guestAction(context, bridges, on, 'start'),
                        icon: const Icon(Icons.play_arrow),
                        label: const Text('Start')),
              ),
            ]),
          ),
        ),
      ),
    );
  }

  static String _status(String s) => s.isEmpty ? 'Unknown' : '${s[0].toUpperCase()}${s.substring(1)}';
}

/// "Add a Proxmox server": through which bridge, its address, its certificate checked by the owner, its token.
class AddProxmoxDialog extends StatefulWidget {
  const AddProxmoxDialog({super.key, required this.bridges});

  final Bridges bridges;

  @override
  State<AddProxmoxDialog> createState() => _AddProxmoxDialogState();
}

class _AddProxmoxDialogState extends State<AddProxmoxDialog> {
  final _address = TextEditingController();
  final _tokenId = TextEditingController();
  final _secret = TextEditingController();
  Computer? _bridge;
  String? _fingerprint;
  bool _same = false;
  bool _busy = false;
  String? _error;

  @override
  void initState() {
    super.initState();
    final all = widget.bridges.bridges;
    _bridge = all.isEmpty ? null : all.first;
  }

  @override
  void dispose() {
    _address.dispose();
    _tokenId.dispose();
    _secret.dispose();
    super.dispose();
  }

  Future<void> _run(Future<void> Function() step) async {
    setState(() {
      _busy = true;
      _error = null;
    });
    try {
      await step();
    } on Object catch (e) {
      _error = errorText(e);
    } finally {
      if (mounted) setState(() => _busy = false);
    }
  }

  Future<void> _check() => _run(() async {
        final b = _bridge;
        if (b == null || _address.text.trim().isEmpty) throw StateError('Give the server\'s address.');
        final data = await widget.bridges.request(b.address, {'op': 'fingerprint', 'address': _address.text.trim()});
        _fingerprint = '${data['fingerprint']}';
        _same = false;
      });

  Future<void> _add() => _run(() async {
        final b = _bridge!;
        final data = await widget.bridges.request(b.address, {
          'op': 'proxmox_add',
          'address': _address.text.trim(),
          'token_id': _tokenId.text.trim(),
          'token_secret': _secret.text.trim(),
          'fingerprint': _fingerprint,
        });
        await widget.bridges.list();
        if (!mounted) return;
        final guests = (data['guests'] as List?)?.length ?? 0;
        final warning = data['warning'] as String?;
        Navigator.pop(context);
        _say(context, warning ?? 'Proxmox ${data['version'] ?? ''} added: $guests guests.');
      });

  @override
  Widget build(BuildContext context) {
    final text = Theme.of(context).textTheme;
    final scheme = Theme.of(context).colorScheme;
    final all = widget.bridges.bridges;
    final hint = text.bodySmall?.copyWith(color: scheme.onSurfaceVariant);
    final fp = _fingerprint;
    // F1 here, and its «?»: how to add one.
    return HelpScope(topic: 'without-the-agent', section: 'proxmox', child: AlertDialog(
      title: const Row(children: [
        Expanded(child: Text('Add a Proxmox server')),
        HelpButton('without-the-agent', section: 'proxmox'),
      ]),
      content: SizedBox(
        width: 520,
        child: SingleChildScrollView(
          child: Column(mainAxisSize: MainAxisSize.min, crossAxisAlignment: CrossAxisAlignment.start, children: [
            Text('A computer of the same network reaches it for you, from anywhere: its agent keeps the server and its '
                'token, and opens the consoles.', style: hint),
            const SizedBox(height: 14),
            if (all.isEmpty)
              Text('No computer with the agent is on to reach it through.', style: text.bodyMedium?.copyWith(color: scheme.error))
            else
              DropdownButtonFormField<String>(
                initialValue: _bridge?.address,
                decoration: const InputDecoration(labelText: 'Through', border: OutlineInputBorder(), isDense: true),
                items: [for (final b in all) DropdownMenuItem(value: b.address, child: Text(b.name))],
                onChanged: fp != null || _busy ? null : (a) => setState(() => _bridge = all.firstWhere((b) => b.address == a)),
              ),
            const SizedBox(height: 12),
            TextField(
              controller: _address,
              enabled: fp == null && !_busy,
              decoration: const InputDecoration(
                  labelText: 'Address', hintText: '192.168.0.10 or pve.lan', border: OutlineInputBorder(), isDense: true),
              onSubmitted: (_) => _check(),
            ),
            if (fp != null) ...[
              const SizedBox(height: 16),
              Text('Its certificate', style: text.titleSmall),
              const SizedBox(height: 4),
              Text('Check this against the server\'s own page: Datacenter → the node → System → Certificates → '
                  'pve-ssl.pem → Fingerprint. If they are the same, nobody is pretending to be your server.', style: hint),
              const SizedBox(height: 8),
              Container(
                padding: const EdgeInsets.all(10),
                decoration: BoxDecoration(color: scheme.surfaceContainerHighest, borderRadius: BorderRadius.circular(8)),
                child: SelectableText(fp, style: mono(text.bodySmall)),
              ),
              CheckboxListTile(
                contentPadding: EdgeInsets.zero,
                controlAffinity: ListTileControlAffinity.leading,
                value: _same,
                onChanged: _busy ? null : (v) => setState(() => _same = v ?? false),
                title: const Text('It is the same'),
              ),
              Text('Its API token', style: text.titleSmall),
              const SizedBox(height: 4),
              Text('In Proxmox: Datacenter → Permissions → API Tokens → Add. Then Datacenter → Permissions → Add → '
                  'API Token Permission, on /vms, with a role that has VM.Audit, VM.Console and VM.PowerMgmt '
                  '(PVEVMUser has them).', style: hint),
              const SizedBox(height: 10),
              TextField(
                controller: _tokenId,
                enabled: !_busy,
                decoration: const InputDecoration(
                    labelText: 'Token ID', hintText: 'root@pam!portlight', border: OutlineInputBorder(), isDense: true),
                onChanged: (_) => setState(() {}),
              ),
              const SizedBox(height: 10),
              TextField(
                controller: _secret,
                enabled: !_busy,
                obscureText: true,
                enableSuggestions: false,
                autocorrect: false,
                decoration: const InputDecoration(labelText: 'Secret', border: OutlineInputBorder(), isDense: true),
                onChanged: (_) => setState(() {}),
              ),
            ],
            if (_error != null) ...[
              const SizedBox(height: 12),
              Text(_error!, style: text.bodySmall?.copyWith(color: scheme.error)),
            ],
          ]),
        ),
      ),
      actions: [
        TextButton(onPressed: _busy ? null : () => Navigator.pop(context), child: const Text('Cancel')),
        if (fp == null)
          FilledButton(onPressed: _busy || _bridge == null ? null : _check, child: Text(_busy ? 'Reaching it…' : 'Next'))
        else
          FilledButton(
            onPressed: _busy || !_same || _tokenId.text.trim().isEmpty || _secret.text.trim().isEmpty ? null : _add,
            child: Text(_busy ? 'Trying it…' : 'Add'),
          ),
      ],
    ));
  }
}

/// The computers without the agent, each through its bridge.
class RemoteSection extends StatelessWidget {
  const RemoteSection({super.key, required this.bridges, required this.onConnect});

  final Bridges bridges;
  final void Function(RemoteComputer) onConnect;

  @override
  Widget build(BuildContext context) {
    final text = Theme.of(context).textTheme;
    final scheme = Theme.of(context).colorScheme;
    return Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
      Row(children: [
        Icon(Icons.connected_tv_outlined, size: 20, color: scheme.primary),
        const SizedBox(width: 8),
        Text('Remote Desktop and VNC', style: text.titleMedium),
        const HelpButton('without-the-agent', section: 'remote-desktop-and-vnc'),
      ]),
      const SizedBox(height: 8),
      Wrap(spacing: 16, runSpacing: 16, children: [
        for (final r in bridges.remotes) _RemoteCard(bridges: bridges, computer: r, onConnect: () => onConnect(r)),
      ]),
    ]);
  }
}

class _RemoteCard extends StatelessWidget {
  const _RemoteCard({required this.bridges, required this.computer, required this.onConnect});

  final Bridges bridges;
  final RemoteComputer computer;
  final VoidCallback onConnect;

  @override
  Widget build(BuildContext context) {
    final text = Theme.of(context).textTheme;
    final scheme = Theme.of(context).colorScheme;
    final r = computer;
    return SizedBox(
      width: 280,
      child: Card(
        clipBehavior: Clip.antiAlias,
        child: InkWell(
          onTap: onConnect,
          child: Padding(
            padding: const EdgeInsets.all(18),
            child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
              // Its last picture (M13).
              CardPicture(target: 'remote:${r.bridge.address}:${r.id}'),
              Row(children: [
                Container(
                  padding: const EdgeInsets.all(10),
                  decoration: BoxDecoration(color: scheme.secondaryContainer, borderRadius: BorderRadius.circular(12)),
                  child: Icon(Icons.desktop_windows_outlined, color: scheme.onSecondaryContainer),
                ),
                const SizedBox(width: 12),
                Expanded(
                  child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
                    Text(r.name, style: text.titleMedium, overflow: TextOverflow.ellipsis),
                    Text(r.kind == 'vnc' ? '${r.address} · VNC' : r.username.isEmpty ? r.address : '${r.address} · ${r.username}',
                        style: text.bodySmall?.copyWith(color: scheme.onSurfaceVariant), overflow: TextOverflow.ellipsis),
                  ]),
                ),
              ]),
              const SizedBox(height: 14),
              Row(children: [
                Icon(Icons.route_outlined, size: 16, color: scheme.onSurfaceVariant),
                const SizedBox(width: 6),
                Expanded(child: Text('Through ${r.bridge.name}', style: text.bodySmall, overflow: TextOverflow.ellipsis)),
                PopupMenuButton<String>(
                  tooltip: 'More',
                  onSelected: (_) => _forget(context),
                  itemBuilder: (_) => const [
                    PopupMenuItem(value: 'forget', child: ListTile(leading: Icon(Icons.link_off), title: Text('Forget this computer'))),
                  ],
                ),
              ]),
              const SizedBox(height: 8),
              Align(
                alignment: Alignment.centerRight,
                child: FilledButton.tonalIcon(onPressed: onConnect, icon: const Icon(Icons.login), label: const Text('Connect')),
              ),
            ]),
          ),
        ),
      ),
    );
  }

  Future<void> _forget(BuildContext context) async {
    final yes = await showDialog<bool>(
      context: context,
      builder: (context) => AlertDialog(
        title: Text('Forget ${computer.name}?'),
        content: Text('${computer.bridge.name} forgets this computer, its user name and its password. '
            'The computer itself stays as it is. You can add it again at any time.'),
        actions: [
          TextButton(onPressed: () => Navigator.pop(context, false), child: const Text('Cancel')),
          FilledButton(onPressed: () => Navigator.pop(context, true), child: const Text('Forget')),
        ],
      ),
    );
    if (yes != true || !context.mounted) return;
    try {
      await bridges.forgetRemote(computer);
    } on Object catch (e) {
      if (context.mounted) _say(context, errorText(e));
    }
  }
}

/// "Add a computer without the agent": through which bridge, how (Remote Desktop or VNC), its address; for Remote
/// Desktop its certificate and its own user name and password, for VNC its VNC password (kept on the bridge).
class AddRemoteDialog extends StatefulWidget {
  const AddRemoteDialog({super.key, required this.bridges});

  final Bridges bridges;

  @override
  State<AddRemoteDialog> createState() => _AddRemoteDialogState();
}

class _AddRemoteDialogState extends State<AddRemoteDialog> {
  final _address = TextEditingController();
  final _username = TextEditingController();
  final _password = TextEditingController();
  final _domain = TextEditingController();
  final _name = TextEditingController();
  Computer? _bridge;
  /// "rdp" or "vnc".
  String _kind = 'rdp';
  /// Remote Desktop: the certificate it showed. VNC has none: the sign-in comes straight after the address.
  String? _fingerprint;
  bool _vncNext = false;
  bool _mine = false;
  bool _busy = false;
  String? _error;

  @override
  void initState() {
    super.initState();
    final all = widget.bridges.bridges;
    _bridge = all.isEmpty ? null : all.first;
  }

  @override
  void dispose() {
    for (final c in [_address, _username, _password, _domain, _name]) {
      c.dispose();
    }
    super.dispose();
  }

  Future<void> _run(Future<void> Function() step) async {
    setState(() {
      _busy = true;
      _error = null;
    });
    try {
      await step();
    } on Object catch (e) {
      _error = errorText(e);
    } finally {
      if (mounted) setState(() => _busy = false);
    }
  }

  Future<void> _check() => _run(() async {
        final b = _bridge;
        if (b == null || _address.text.trim().isEmpty) throw StateError('Give the computer\'s address.');
        if (_kind == 'vnc') {
          _vncNext = true;
          return;
        }
        final data = await widget.bridges.request(b.address, {'op': 'rdp_fingerprint', 'address': _address.text.trim()});
        _fingerprint = '${data['fingerprint']}';
        _mine = false;
      });

  Future<void> _add() => _run(() async {
        final b = _bridge!;
        final vnc = _kind == 'vnc';
        final data = await widget.bridges.request(b.address, {
          'op': 'remote_add',
          'kind': _kind,
          'address': _address.text.trim(),
          'username': vnc ? '' : _username.text.trim(),
          'password': _password.text,
          'domain': vnc ? '' : _domain.text.trim(),
          'fingerprint': vnc ? '' : _fingerprint,
          'name': _name.text.trim(),
        });
        await widget.bridges.list();
        if (!mounted) return;
        Navigator.pop(context);
        _say(context, '${data['name'] ?? 'The computer'} added.');
      });

  @override
  Widget build(BuildContext context) {
    final text = Theme.of(context).textTheme;
    final scheme = Theme.of(context).colorScheme;
    final all = widget.bridges.bridges;
    final hint = text.bodySmall?.copyWith(color: scheme.onSurfaceVariant);
    final fp = _fingerprint;
    final vnc = _kind == 'vnc';
    // The address is given; what follows is the sign-in.
    final signIn = fp != null || _vncNext;
    InputDecoration field(String label, [String? hintText]) =>
        InputDecoration(labelText: label, hintText: hintText, border: const OutlineInputBorder(), isDense: true);
    return HelpScope(topic: 'without-the-agent', section: 'remote-desktop-and-vnc', child: AlertDialog(
      title: const Row(children: [
        Expanded(child: Text('Add a computer without the agent')),
        HelpButton('without-the-agent', section: 'remote-desktop-and-vnc'),
      ]),
      content: SizedBox(
        width: 520,
        child: SingleChildScrollView(
          child: Column(mainAxisSize: MainAxisSize.min, crossAxisAlignment: CrossAxisAlignment.start, children: [
            Text('A computer of the same network reaches its Remote Desktop or VNC for you, from anywhere: its agent '
                'keeps the sign-in, and sends you the screen.', style: hint),
            const SizedBox(height: 14),
            SegmentedButton<String>(
              segments: const [
                ButtonSegment(value: 'rdp', label: Text('Remote Desktop'), icon: Icon(Icons.desktop_windows_outlined)),
                ButtonSegment(value: 'vnc', label: Text('VNC'), icon: Icon(Icons.screen_share_outlined)),
              ],
              selected: {_kind},
              onSelectionChanged: signIn || _busy ? null : (v) => setState(() => _kind = v.first),
            ),
            const SizedBox(height: 14),
            if (all.isEmpty)
              Text('No computer with the agent is on to reach it through.', style: text.bodyMedium?.copyWith(color: scheme.error))
            else
              DropdownButtonFormField<String>(
                initialValue: _bridge?.address,
                decoration: field('Through'),
                items: [for (final b in all) DropdownMenuItem(value: b.address, child: Text(b.name))],
                onChanged: signIn || _busy ? null : (a) => setState(() => _bridge = all.firstWhere((b) => b.address == a)),
              ),
            const SizedBox(height: 12),
            TextField(
              controller: _address,
              enabled: !signIn && !_busy,
              decoration: field('Address', vnc ? '192.168.0.20 or 192.168.0.20:5901' : '192.168.0.20 or office-pc.lan'),
              onSubmitted: (_) => _check(),
            ),
            if (fp != null) ...[
              const SizedBox(height: 16),
              Text('Its certificate', style: text.titleSmall),
              const SizedBox(height: 4),
              Text('What the computer showed. From now on the bridge takes only this one: if it ever changes, it says '
                  'so instead of connecting.', style: hint),
              const SizedBox(height: 8),
              Container(
                padding: const EdgeInsets.all(10),
                decoration: BoxDecoration(color: scheme.surfaceContainerHighest, borderRadius: BorderRadius.circular(8)),
                child: SelectableText(fp, style: mono(text.bodySmall)),
              ),
              CheckboxListTile(
                contentPadding: EdgeInsets.zero,
                controlAffinity: ListTileControlAffinity.leading,
                value: _mine,
                onChanged: _busy ? null : (v) => setState(() => _mine = v ?? false),
                title: const Text('It is my computer'),
              ),
              Text('Its sign-in', style: text.titleSmall),
              const SizedBox(height: 4),
              Text('The user name and password of the computer itself. They stay on the bridge. Windows needs Remote '
                  'Desktop on: Settings → System → Remote Desktop (Pro editions).', style: hint),
              const SizedBox(height: 10),
              TextField(controller: _username, enabled: !_busy, autocorrect: false, decoration: field('User name'),
                  onChanged: (_) => setState(() {})),
              const SizedBox(height: 10),
              TextField(
                controller: _password,
                enabled: !_busy,
                obscureText: true,
                enableSuggestions: false,
                autocorrect: false,
                decoration: field('Password'),
              ),
              const SizedBox(height: 10),
              TextField(controller: _domain, enabled: !_busy, autocorrect: false, decoration: field('Domain (if it has one)')),
              const SizedBox(height: 10),
              TextField(controller: _name, enabled: !_busy, decoration: field('Name in the list (optional)')),
            ],
            if (_vncNext) ...[
              const SizedBox(height: 16),
              Text('Its VNC password', style: text.titleSmall),
              const SizedBox(height: 4),
              Text('The password set in the computer\'s VNC server; leave it empty if it has none. It stays on the bridge. '
                  'VNC sends the screen without encryption inside your network; from the bridge to you it goes through '
                  'your tailnet.', style: hint),
              const SizedBox(height: 10),
              TextField(
                controller: _password,
                enabled: !_busy,
                obscureText: true,
                enableSuggestions: false,
                autocorrect: false,
                decoration: field('VNC password'),
                onSubmitted: (_) => _add(),
              ),
              const SizedBox(height: 10),
              TextField(controller: _name, enabled: !_busy, decoration: field('Name in the list (optional)')),
            ],
            if (_error != null) ...[
              const SizedBox(height: 12),
              Text(_error!, style: text.bodySmall?.copyWith(color: scheme.error)),
            ],
          ]),
        ),
      ),
      actions: [
        TextButton(onPressed: _busy ? null : () => Navigator.pop(context), child: const Text('Cancel')),
        if (!signIn)
          FilledButton(onPressed: _busy || _bridge == null ? null : _check, child: Text(_busy ? 'Reaching it…' : 'Next'))
        else
          FilledButton(onPressed: _busy || (fp != null && !_mine) ? null : _add, child: Text(_busy ? 'Signing in…' : 'Add')),
      ],
    ));
  }
}
