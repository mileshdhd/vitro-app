package app.vitro.mobile;

import android.app.Activity;
import android.app.AlertDialog;
import android.content.res.ColorStateList;
import android.graphics.Insets;
import android.graphics.Typeface;
import android.graphics.drawable.GradientDrawable;
import android.graphics.drawable.RippleDrawable;
import android.os.Build;
import android.os.Bundle;
import android.text.InputFilter;
import android.text.InputType;
import android.view.Gravity;
import android.view.View;
import android.view.WindowInsets;
import android.view.WindowManager;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputMethodManager;
import android.widget.CheckBox;
import android.widget.EditText;
import android.widget.FrameLayout;
import android.widget.HorizontalScrollView;
import android.widget.ImageView;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.TextView;
import android.widget.Toast;
import java.nio.ByteBuffer;
import java.nio.CharBuffer;
import java.nio.charset.StandardCharsets;
import java.util.List;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;

/** Foreground-only desktop viewer. Each saved connection needs a new biometric prompt. */
public final class MainActivity extends Activity {
    private static final int WHITE = 0xfff3f6ff, SOFT = 0xffb6c2da, BLUE = 0xffa4c6ff;
    private static final int FILL = -1, WRAP = -2;
    private static final ExecutorService WORK = Executors.newSingleThreadExecutor();
    private Vault vault;
    private FrameLayout root;
    private EditText code, pass, message;
    private CheckBox remember, trust;
    private TextView status;
    private DesktopView desktop;
    private AlertDialog relayPrompt;
    private volatile int generation;
    private boolean busy, nativeStarted;
    private String current = "";

    @SuppressWarnings("deprecation") // Explicit edge-to-edge layout on Android 11–14.
    @Override protected void onCreate(Bundle saved) {
        super.onCreate(saved);
        getWindow().addFlags(WindowManager.LayoutParams.FLAG_SECURE);
        if (Build.VERSION.SDK_INT < 35) getWindow().setDecorFitsSystemWindows(false);
        root = new FrameLayout(this);
        root.setImportantForAutofill(View.IMPORTANT_FOR_AUTOFILL_NO_EXCLUDE_DESCENDANTS);
        root.setImportantForContentCapture(View.IMPORTANT_FOR_CONTENT_CAPTURE_NO_EXCLUDE_DESCENDANTS);
        root.setBackground(new GradientDrawable(GradientDrawable.Orientation.TL_BR,
                new int[]{0xff273550, 0xff141a28, 0xff0d0f17}));
        root.setOnApplyWindowInsetsListener((v, window) -> {
            Insets i = window.getInsets(WindowInsets.Type.systemBars() | WindowInsets.Type.displayCutout() | WindowInsets.Type.ime());
            v.setPadding(i.left, i.top, i.right, i.bottom);
            return WindowInsets.CONSUMED;
        });
        setContentView(root);
        vault = new Vault(this);
        if (Build.VERSION.SDK_INT >= 33) {
            getOnBackInvokedDispatcher().registerOnBackInvokedCallback(0, this::back);
        }
        home("");
    }

    private int dp(int n) { return Math.round(n * getResources().getDisplayMetrics().density); }
    private GradientDrawable panel(int fill, int corner) {
        GradientDrawable shape = new GradientDrawable();
        shape.setColor(fill);
        shape.setCornerRadius(dp(corner));
        shape.setStroke(1, 0x36c6d8ff);
        return shape;
    }

    private LinearLayout stack(boolean row) {
        LinearLayout box = new LinearLayout(this);
        box.setOrientation(row ? LinearLayout.HORIZONTAL : LinearLayout.VERTICAL);
        box.setGravity(row ? Gravity.CENTER_VERTICAL : Gravity.START);
        return box;
    }

    private void add(LinearLayout box, View v, int top) {
        LinearLayout.LayoutParams params = new LinearLayout.LayoutParams(FILL, WRAP);
        params.topMargin = dp(top);
        box.addView(v, params);
    }

    private void flex(LinearLayout row, View view) {
        row.addView(view, new LinearLayout.LayoutParams(0, WRAP, 1));
    }

    private TextView text(String value, int sp, int color, boolean bold) {
        TextView v = new TextView(this);
        v.setText(value);
        v.setTextSize(sp);
        v.setTextColor(color);
        v.setTypeface(Typeface.create(bold ? "sans-serif-medium" : "sans-serif", Typeface.NORMAL));
        v.setLineSpacing(0, 1.08f);
        return v;
    }

    private TextView button(String title, boolean primary, Runnable action) {
        TextView b = new android.widget.Button(this);
        b.setAllCaps(false);
        b.setTextSize(primary ? 16 : 14);
        b.setTypeface(Typeface.create("sans-serif-medium", Typeface.NORMAL));
        b.setText(title);
        b.setMinWidth(dp(46));
        b.setMinimumWidth(dp(46));
        b.setMinHeight(dp(primary ? 52 : 46));
        b.setGravity(Gravity.CENTER);
        b.setTextColor(primary ? 0xff12213b : WHITE);
        b.setPadding(dp(13), dp(8), dp(13), dp(8));
        b.setBackground(new RippleDrawable(ColorStateList.valueOf(0x42629bee),
                panel(primary ? 0xffa6caff : 0x19d9e6ff, 14), null));
        b.setStateListAnimator(null);
        b.setOnClickListener(v -> action.run());
        return b;
    }

    private EditText field(String hint, boolean password) {
        EditText e = new EditText(this);
        e.setSingleLine(true);
        e.setTextSize(16);
        e.setHint(hint);
        e.setTextColor(WHITE);
        e.setHintTextColor(0xff95a5c1);
        e.setInputType(InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS |
                (password ? InputType.TYPE_TEXT_VARIATION_PASSWORD : InputType.TYPE_TEXT_VARIATION_VISIBLE_PASSWORD));
        e.setTypeface(Typeface.DEFAULT);
        e.setBackground(panel(0x55060912, 14));
        e.setPadding(dp(14), dp(12), dp(14), dp(12));
        e.setMinHeight(dp(52));
        e.setSaveEnabled(false);
        e.setFilters(new InputFilter[]{new InputFilter.LengthFilter(512)});
        e.setImeOptions(EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING | EditorInfo.IME_FLAG_NO_EXTRACT_UI |
                (password ? EditorInfo.IME_ACTION_GO : EditorInfo.IME_ACTION_NEXT));
        return e;
    }

    private void home(String error) {
        root.removeAllViews();
        ScrollView scroll = new ScrollView(this);
        root.addView(scroll, new FrameLayout.LayoutParams(FILL, FILL));
        FrameLayout page = new FrameLayout(this);
        scroll.addView(page, new FrameLayout.LayoutParams(FILL, WRAP));
        LinearLayout form = stack(false);
        form.setPadding(dp(18), dp(25), dp(18), dp(28));
        page.addView(form, new FrameLayout.LayoutParams(FILL, WRAP, Gravity.TOP | Gravity.CENTER_HORIZONTAL));
        page.addOnLayoutChangeListener((v, l, t, r, b, ol, ot, or, ob) -> {
            int width = Math.min(dp(540), r - l);
            if (form.getLayoutParams().width != width) {
                form.getLayoutParams().width = width;
                form.requestLayout();
            }
        });
        LinearLayout logo = stack(true);
        ImageView mark = new ImageView(this);
        mark.setImageResource(R.drawable.vitro);
        logo.addView(mark, dp(46), dp(46));
        TextView brand = text("Vitro", 29, WHITE, true);
        brand.setPadding(dp(10), 0, 0, 0);
        flex(logo, brand);
        logo.addView(text("Android", 14, SOFT, false));
        add(form, logo, 0);

        List<String> saved = vault.targets();
        if (!saved.isEmpty()) {
            add(form, text("Мои компьютеры", 19, WHITE, true), 22);
            add(form, text("Нажмите для входа по биометрии. Удерживайте для привязки телефона.", 14, SOFT, false), 4);
            for (String target : saved) {
                LinearLayout row = stack(true);
                TextView open = button(Viewport.displayTarget(target), false, () -> unlock(target, false));
                open.setContentDescription("Войти по биометрии · " + target);
                open.setOnLongClickListener(v -> {
                    new AlertDialog.Builder(this).setTitle("Привязать телефон?")
                            .setMessage("Для " + target + " понадобится постоянный пароль. Сверьте код на ПК и телефоне. После привязки этот телефон сможет управлять ПК без нового запроса.")
                            .setNegativeButton("Отмена", null)
                            .setPositiveButton("Привязать", (dialog, which) -> unlock(target, true)).show();
                    return true;
                });
                flex(row, open);
                TextView clear = button("Забыть", false, () -> forget(target));
                LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(WRAP, WRAP);
                lp.leftMargin = dp(8);
                row.addView(clear, lp);
                add(form, row, 10);
            }
        }

        LinearLayout card = stack(false);
        card.setBackground(panel(0x78293449, 23));
        card.setPadding(dp(18), dp(19), dp(18), dp(18));
        add(form, card, 22);
        add(card, text("Удалённый доступ", 21, WHITE, true), 0);
        add(card, text("Для связи без посредников вставьте код Vitro Direct с компьютера.", 14, SOFT, false), 5);
        if (!error.isEmpty()) {
            TextView note = text(error, 14, 0xffffbaac, false);
            note.setAccessibilityLiveRegion(View.ACCESSIBILITY_LIVE_REGION_POLITE);
            add(card, note, 11);
        }
        code = field("Код или IP-адрес", false);
        code.setText(current);
        code.setSelection(current.length());
        pass = field("Пароль компьютера", true);
        add(card, code, 18);
        add(card, pass, 10);
        code.setOnEditorActionListener((v, id, event) -> { pass.requestFocus(); return true; });
        pass.setOnEditorActionListener((v, id, event) -> { manual(); return true; });
        boolean available = vault.available();
        remember = new CheckBox(this);
        remember.setText("Вход по биометрии");
        remember.setTextSize(15);
        remember.setTextColor(available ? WHITE : SOFT);
        remember.setEnabled(available);
        remember.setMinHeight(dp(46));
        remember.setSaveEnabled(false);
        add(card, remember, 6);
        trust = new CheckBox(this);
        trust.setText("Вход без подтверждения на ПК");
        trust.setTextSize(15);
        trust.setTextColor(WHITE);
        trust.setMinHeight(dp(46));
        trust.setVisibility(available ? View.VISIBLE : View.GONE);
        trust.setSaveEnabled(false);
        trust.setOnCheckedChangeListener((box, checked) -> {
            if (checked) remember.setChecked(true);
        });
        remember.setOnCheckedChangeListener((box, checked) -> {
            if (!checked) trust.setChecked(false);
        });
        add(card, trust, 0);
        add(card, text(available ?
                "Для привязки используйте постоянный пароль. Разрешите управление один раз на ПК. Дальше биометрия заменит ввод пароля." :
                "Для сохранения пароля настройте отпечаток пальца или другую надёжную биометрию Android.", 13, SOFT, false), 0);
        add(card, button("Подключиться", true, this::manual), 18);
        add(form, text("Оставьте Vitro открытой на ПК. Если видите «Вход в это окно», включите его. "
                + "Для «Авто-P2P» разрешите ретранслятор на ПК и телефоне. На телефоне разрешение действует один сеанс.", 13, SOFT, false), 16);
    }

    private void forget(String target) {
        new AlertDialog.Builder(this).setTitle("Забыть компьютер?")
                .setMessage("С этого телефона будут удалены данные входа и ключ для " + target + ". На ПК отозвать доступ можно в разделе «Доверенные телефоны».")
                .setNegativeButton("Отмена", null)
                .setPositiveButton("Забыть", (dialog, which) -> {
                    vault.forget(target);
                    WORK.execute(() -> {
                        try {
                            DeviceKey.forget(target);
                        } catch (IllegalStateException failure) {
                            runOnUiThread(() -> Toast.makeText(this, "Ключ не удалён. Отзовите доступ на ПК.", Toast.LENGTH_LONG).show());
                        }
                    });
                    if (target.equals(current)) current = "";
                    pass.getText().clear();
                    home("");
                }).show();
    }

    private void waiting(String target) {
        busy = true;
        current = target;
        hideKeyboard();
        pass.getText().clear();
        root.removeAllViews();
        LinearLayout box = stack(false);
        box.setPadding(dp(28), dp(18), dp(28), dp(18));
        status = text("Подтвердите вход по биометрии", 20, WHITE, true);
        add(box, status, 0);
        add(box, text(Viewport.displayTarget(current), 15, SOFT, false), 12);
        add(box, button("Отмена", false, () -> disconnect("")), 20);
        root.addView(box, new FrameLayout.LayoutParams(FILL, WRAP, Gravity.CENTER));
    }

    // Only the positive action for this specific address can continue.
    // A saved login or a trusted phone never stores relay consent.
    private void confirmRoute(String target, Runnable proceed) {
        if (busy || relayPrompt != null || isFinishing() || isDestroyed()) return;
        switch (Viewport.relayFor(target)) {
            case NONE:
                proceed.run();
                return;
            case INVALID_CODE:
                Toast.makeText(this, "Проверьте интернет-код компьютера.", Toast.LENGTH_LONG).show();
                return;
            case ASK:
                break;
        }
        hideKeyboard();
        ScrollView scroll = new ScrollView(this);
        LinearLayout box = stack(false);
        box.setPadding(dp(22), dp(22), dp(22), dp(20));
        scroll.addView(box);
        AlertDialog prompt = new AlertDialog.Builder(this).setView(scroll).create();
        prompt.getWindow().addFlags(WindowManager.LayoutParams.FLAG_SECURE);
        add(box, text("Авто-P2P на один сеанс", 20, WHITE, true), 0);
        add(box, text("Компьютер " + Viewport.target(target), 15, BLUE, true), 8);
        add(box, text("Внешние серверы iroh помогут найти ПК. Пока прямого соединения нет, "
                + "зашифрованные данные сеанса могут идти через ретранслятор iroh.", 15, SOFT, false), 14);
        add(box, button("Включить ретранслятор", true, () -> {
            if (relayPrompt != prompt || !prompt.isShowing()) return;
            dismissRelayPrompt();
            if (!busy && !isFinishing() && !isDestroyed()) proceed.run();
        }), 20);
        add(box, button("Не сейчас", false, prompt::cancel), 10);
        prompt.setOnDismissListener(dialog -> {
            if (relayPrompt == prompt) relayPrompt = null;
        });
        relayPrompt = prompt;
        prompt.show();
    }

    private void dismissRelayPrompt() {
        if (relayPrompt == null) return;
        AlertDialog prompt = relayPrompt;
        relayPrompt = null;
        prompt.dismiss();
    }

    private void manual() {
        if (busy) return;
        String target = Viewport.target(code.getText().toString());
        if (target.isEmpty()) { code.setError("Введите код компьютера"); return; }
        if (pass.length() == 0) { pass.setError("Введите пароль"); return; }
        confirmRoute(target, () -> manualLogin(target));
    }

    private void manualLogin(String target) {
        if (!target.equals(Viewport.target(code.getText().toString())) || pass.length() == 0) return;
        ByteBuffer bytes = StandardCharsets.UTF_8.encode(CharBuffer.wrap(pass.getText()));
        byte[] password = new byte[bytes.remaining()];
        bytes.get(password);
        if (bytes.hasArray()) Vault.wipe(bytes.array());
        boolean enroll = trust.isChecked();
        boolean save = remember.isChecked() || enroll;
        waiting(target);
        connect(target, password, save, enroll, null);
    }

    private void unlock(String target, boolean enroll) {
        confirmRoute(target, () -> savedLogin(target, enroll));
    }

    private void savedLogin(String target, boolean enroll) {
        waiting(target);
        vault.unlock(target, (record, error) -> {
            if (error != null) { disconnect(error); return; }
            SavedLogin login;
            try {
                login = SavedLogin.open(record);
            } catch (IllegalArgumentException invalid) {
                disconnect("Сохранённый вход недоступен. Введите пароль заново.");
                return;
            }
            connect(target, login.password, enroll, enroll, login.publicKey);
        });
    }

    private void connect(String target, byte[] password, boolean save, boolean enroll, byte[] expectedKey) {
        status.setText(enroll ? "Готовим привязку телефона…" : "Подключаемся…");
        final int turn = ++generation;
        nativeStarted = true;
        WORK.execute(() -> {
            if (turn != generation) {
                Vault.wipe(password);
                return;
            }
            // Only the biometric vault can supply an expectedKey. A key left
            // after a cancelled attempt never opts an ordinary login into trust.
            byte[] attempt = save ? password.clone() : password;
            byte[] pending = null;
            int result;
            try {
                if (enroll || expectedKey != null) {
                    DeviceKey device = DeviceKey.load(target, enroll);
                    if (device == null || (!enroll && !java.util.Arrays.equals(expectedKey, device.publicKey()))) {
                        result = -13;
                    } else {
                        if (enroll) {
                            String fingerprint = device.fingerprint();
                            runOnUiThread(() -> {
                                if (turn == generation) status.setText("Код телефона  " + fingerprint
                                        + "\n\nСверьте его на ПК. Если код совпал, нажмите «Доверять».");
                            });
                        }
                        result = turn == generation ? Bridge.connectDevice(target, attempt, device, enroll) : -9;
                        if (result == 0 && enroll) pending = SavedLogin.pair(password, device.publicKey());
                    }
                } else {
                    result = Bridge.connect(target, attempt);
                    if (result == 0 && save) pending = password;
                }
            } catch (java.security.GeneralSecurityException | java.io.IOException | RuntimeException unavailable) {
                result = -14;
            } finally {
                Vault.wipe(attempt);
                if (pending != password) Vault.wipe(password);
            }
            if (turn != generation) {
                Vault.wipe(pending);
                Bridge.close();
                return;
            }
            final int outcome = result;
            final byte[] toSave = pending;
            runOnUiThread(() -> {
                if (turn != generation) { Vault.wipe(toSave); return; }
                if (outcome != 0) { disconnect(reason(outcome)); return; }
                showDesktop();
                if (toSave != null) {
                    vault.save(target, toSave, (unused, note) -> {
                        String saved = enroll ? "Телефон привязан. Подтверждать вход на ПК больше не нужно." : "Вход по биометрии сохранён";
                        String failure = enroll ? "Вход не сохранён. Повторите привязку или отзовите доступ на ПК." : "Пароль не сохранён. " + note;
                        Toast.makeText(this, note == null ? saved : failure, Toast.LENGTH_LONG).show();
                    });
                }
                poll(turn);
            });
        });
    }

    private void showDesktop() {
        root.removeAllViews();
        getWindow().addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
        LinearLayout screen = stack(false);
        root.addView(screen, new FrameLayout.LayoutParams(FILL, FILL));
        desktop = new DesktopView(this);
        screen.addView(desktop, new LinearLayout.LayoutParams(FILL, 0, 1f));
        LinearLayout input = stack(true);
        message = field("Текст для ПК", false);
        message.setImeOptions(EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING | EditorInfo.IME_FLAG_NO_EXTRACT_UI |
                EditorInfo.IME_ACTION_SEND);
        message.setOnEditorActionListener((v, id, event) -> { sendText(); return true; });
        flex(input, message);
        input.addView(button("Отправить", false, this::sendText));
        input.setVisibility(View.GONE);
        add(screen, input, 0);

        LinearLayout bar = stack(true);
        bar.setPadding(dp(5), dp(4), dp(5), dp(5));
        HorizontalScrollView scroll = new HorizontalScrollView(this);
        scroll.setHorizontalScrollBarEnabled(false);
        LinearLayout tools = stack(true);
        scroll.addView(tools);
        flex(bar, scroll);
        tool(tools, "Текст", () -> {
            if (input.getVisibility() == View.VISIBLE) {
                input.setVisibility(View.GONE);
                hideKeyboard();
            } else {
                input.setVisibility(View.VISIBLE);
                message.requestFocus();
                message.post(() -> {
                    if (message != null) getSystemService(InputMethodManager.class).showSoftInput(message, 0);
                });
            }
        });
        tool(tools, "⌫", () -> Bridge.key(8)).setContentDescription("Стереть символ на ПК");
        tool(tools, "Enter", () -> Bridge.key(13));
        tool(tools, "Esc", () -> Bridge.key(27));
        TextView drag = tool(tools, "Зажать", () -> {});
        drag.setOnClickListener(v -> {
            boolean on = desktop.toggleDrag();
            drag.setText(on ? "Отпустить" : "Зажать");
            drag.setTextColor(on ? BLUE : WHITE);
        });
        tool(tools, "Вписать", () -> desktop.fit());
        tool(tools, "Tab", () -> Bridge.key(9));
        tool(tools, "←", () -> Bridge.key(37));
        tool(tools, "↑", () -> Bridge.key(38));
        tool(tools, "↓", () -> Bridge.key(40));
        tool(tools, "→", () -> Bridge.key(39));
        tool(tools, "Помощь", () -> new AlertDialog.Builder(this).setTitle("Управление")
                .setMessage("Касание — левый клик. Удержание — правый. Проведите двумя пальцами для прокрутки или разведите их для увеличения. Перемещайте увеличенный экран одним пальцем.\n\n«Зажать» включает перетаскивание. В режиме «Текст» напишите фразу и нажмите «Отправить». Enter отправляется отдельно.\n\nПри уходе из Vitro соединение закроется.")
                .setPositiveButton("Понятно", null).show());
        TextView quit = tool(bar, "Выйти", () -> disconnect(""));
        quit.setTextColor(0xffffafa7);
        add(screen, bar, 0);
    }

    private TextView tool(LinearLayout row, String name, Runnable run) {
        TextView b = button(name, false, run);
        LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(WRAP, WRAP);
        lp.leftMargin = dp(4);
        row.addView(b, lp);
        return b;
    }

    private void sendText() {
        if (message == null || message.length() == 0) return;
        Bridge.send(4, 0, 0, message.getText().toString());
        message.getText().clear();
    }

    // At most one frame in flight. Native reads only the newest decoded image.
    private void poll(int turn) {
        if (turn != generation) return;
        WORK.execute(() -> {
            if (turn != generation) return;
            int[] frame = Bridge.poll();
            runOnUiThread(() -> {
                if (turn != generation) return;
                if (frame != null) {
                    if (frame.length == 1) { disconnect(reason(frame[0])); return; }
                    if (!desktop.update(frame)) { disconnect(reason(-11)); return; }
                }
                root.postOnAnimation(() -> poll(turn));
            });
        });
    }

    private String reason(int code) {
        switch (code) {
            case -1: return "Проверьте код Vitro или IP-адрес. Старые ID из 9 цифр не поддерживаются.";
            case -2: return "Проверьте пароль.";
            case -3: return "ПК недоступен. Проверьте сеть и код в открытой Vitro на ПК.";
            case -4: return "Пароль не подошёл. Если пароль сменился, введите новый.";
            case -5: return "Компьютер занят. Попробуйте позже.";
            case -6: return "Слишком много попыток. Подождите перед повторным входом.";
            case -7: return "Обновите Vitro на ПК и телефоне.";
            case -8: return "На компьютере не подтвердили вход.";
            case -9: return "Подключение отменено.";
            case -10: return "Соединение с ПК закрыто.";
            case -11: return "Изображение недоступно. Попробуйте уменьшить разрешение экрана ПК.";
            case -13: return "ПК не узнал телефон или доступ отозван. Для новой привязки удерживайте компьютер в списке.";
            case -14: return "Не удалось привязать телефон. Проверьте биометрию, постоянный пароль и версию Vitro на ПК. При установленной службе используйте код открытой Vitro.";
            case -15: return "Не удалось подключиться напрямую. Скопируйте свежий код с ПК и проверьте, разрешён ли вход в Vitro. Для локального кода подключитесь к той же сети Wi-Fi, что и ПК.";
            default: return "Не удалось установить соединение.";
        }
    }

    private void hideKeyboard() {
        getSystemService(InputMethodManager.class).hideSoftInputFromWindow(root.getWindowToken(), 0);
    }

    private void disconnect(String note) {
        ++generation;
        vault.cancel();
        if (desktop != null) desktop.stop();
        desktop = null;
        if (message != null) message.getText().clear();
        message = null;
        if (nativeStarted) Bridge.close();
        nativeStarted = busy = false;
        getWindow().clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
        hideKeyboard();
        if (!isFinishing() && !isDestroyed()) home(note);
    }

    private void back() {
        if (relayPrompt != null) dismissRelayPrompt();
        else if (busy) disconnect("");
        else finish();
    }

    @SuppressWarnings("deprecation")
    @Override public void onBackPressed() { back(); }

    @Override protected void onPause() {
        if (desktop != null) Bridge.event(5, 0, 0);
        super.onPause();
    }

    @Override protected void onStop() {
        dismissRelayPrompt();
        if (busy) disconnect("Сеанс завершён при сворачивании Vitro.");
        else {
            vault.cancel();
            pass.getText().clear();
        }
        super.onStop();
    }

    @Override protected void onDestroy() {
        dismissRelayPrompt();
        if (busy) disconnect("");
        else vault.cancel();
        super.onDestroy();
    }
}
