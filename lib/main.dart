import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import 'src/app_state.dart';
import 'src/rust/frb_generated.dart';
import 'src/ui/home_page.dart';

Future<void> main(List<String> args) async {
  WidgetsFlutterBinding.ensureInitialized();
  await RustLib.init();
  final state = AppState();
  // Links (from Findstow) given to a second launch while Reelstow is open arrive here.
  const MethodChannel('reelstow/open').setMethodCallHandler((call) async {
    if (call.method == 'open' && call.arguments is String) {
      state.openLinks((call.arguments as String).split('\n'));
    }
  });
  await state.start();
  state.openLinks(args);
  runApp(ReelstowApp(state: state));
}

class ReelstowApp extends StatelessWidget {
  const ReelstowApp({super.key, required this.state});

  final AppState state;

  @override
  Widget build(BuildContext context) {
    const seed = Color(0xFF4F7CFF);
    return MaterialApp(
      title: 'Reelstow',
      debugShowCheckedModeBanner: false,
      themeMode: ThemeMode.system,
      theme: ThemeData(
        colorScheme: ColorScheme.fromSeed(seedColor: seed),
        useMaterial3: true,
      ),
      darkTheme: ThemeData(
        colorScheme:
            ColorScheme.fromSeed(seedColor: seed, brightness: Brightness.dark),
        useMaterial3: true,
      ),
      home: HomePage(state: state),
    );
  }
}
