package app.vitro.mobile;

import android.app.Activity;
import android.hardware.biometrics.BiometricManager;
import android.hardware.biometrics.BiometricPrompt;
import android.os.CancellationSignal;
import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyPermanentlyInvalidatedException;
import android.security.keystore.KeyProperties;
import android.util.Base64;

import java.io.DataInputStream;
import java.io.DataOutputStream;
import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.security.KeyStore;
import java.security.MessageDigest;
import java.security.NoSuchAlgorithmException;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collections;
import java.util.List;
import java.util.concurrent.Executor;
import java.util.concurrent.Executors;
import javax.crypto.AEADBadTagException;
import javax.crypto.Cipher;
import javax.crypto.KeyGenerator;
import javax.crypto.SecretKey;
import javax.crypto.spec.GCMParameterSpec;

/**
 * Activity-scoped, main-thread API. Pass exactly the canonical address used for
 * the connection. Call cancel on target changes, onStop and onDestroy. Cancelling
 * explicitly retires the callback, including any queued authentication result.
 */
final class Vault {
    interface Callback {
        // The caller owns a successful unlock result and must wipe it after use.
        void done(byte[] password, String error);
    }

    private static final Executor WORK = Executors.newSingleThreadExecutor();
    private static final String STORE = "AndroidKeyStore";
    private static final int STRONG = BiometricManager.Authenticators.BIOMETRIC_STRONG;
    private static final int IV = 12, TAG = 16, LIMIT = 4096;
    private static final String AGAIN = "Введите пароль вручную и сохраните его заново";
    private static final String CANCELLED = "Отменено";
    private final Activity activity;
    private final Executor main;
    private final File folder;
    private Request active;

    Vault(Activity activity) {
        this.activity = activity;
        main = activity.getMainExecutor();
        folder = new File(activity.getNoBackupFilesDir(), "vitro-vault-v1");
    }

    boolean available() {
        try {
            BiometricManager manager = activity.getSystemService(BiometricManager.class);
            return manager != null && manager.canAuthenticate(STRONG) == BiometricManager.BIOMETRIC_SUCCESS;
        } catch (RuntimeException unavailable) {
            return false;
        }
    }

    private static boolean valid(String target) {
        if (target == null || target.isEmpty() || target.length() > 512) return false;
        for (int i = 0; i < target.length(); i++) {
            char c = target.charAt(i);
            if (Character.isISOControl(c) || Character.isWhitespace(c) || Character.isSurrogate(c)) return false;
        }
        return true;
    }

    private File entry(String target) {
        try {
            byte[] digest = MessageDigest.getInstance("SHA-256").digest(target.getBytes(StandardCharsets.UTF_8));
            String id = Base64.encodeToString(digest, Base64.URL_SAFE | Base64.NO_PADDING | Base64.NO_WRAP);
            return new File(folder, "vitro.pc.v1." + id);
        } catch (NoSuchAlgorithmException impossible) {
            throw new AssertionError(impossible);
        }
    }

    boolean has(String target) {
        return valid(target) && entry(target).isFile();
    }

    List<String> targets() {
        List<String> codes = new ArrayList<>();
        File[] files = folder.listFiles();
        if (files == null) return codes;
        for (File file : files) {
            if (!file.getName().startsWith("vitro.pc.v1.") || file.length() > 8192) continue;
            try (DataInputStream data = new DataInputStream(new FileInputStream(file))) {
                String code = data.readUTF();
                if (valid(code) && entry(code).equals(file)) codes.add(code);
            } catch (IOException ignored) {
                // An incomplete record is never an authority to select a PC.
            }
        }
        Collections.sort(codes);
        return codes;
    }

    /** Call only after successful manual authentication and explicit opt-in.
     * Takes ownership of the login record even on failure or cancellation. */
    void save(String target, byte[] password, Callback cb) {
        start(target, password, true, cb);
    }

    void unlock(String target, Callback cb) {
        start(target, null, false, cb);
    }

    private void start(String target, byte[] password, boolean save, Callback cb) {
        cancel();
        if (!valid(target) || (save && (password == null || password.length == 0 || password.length > LIMIT))) {
            wipe(password);
            if (alive()) cb.done(null, "Проверьте код и пароль");
            return;
        }
        Request request = new Request(target, password, save, cb);
        active = request;
        if (!alive()) cancel();
        else if (!available()) request.finish("Настройте надёжную биометрию в Android");
        else WORK.execute(request::prepare);
    }

    private boolean alive() {
        return !activity.isFinishing() && !activity.isDestroyed();
    }

    static void wipe(byte[] bytes) {
        if (bytes != null) Arrays.fill(bytes, (byte) 0);
    }

    void cancel() {
        Request request = active;
        if (request == null) return;
        active = null;
        request.clear();
        request.signal.cancel();
    }

    void forget(String target) {
        if (!valid(target)) return;
        if (active != null && active.target.equals(target)) cancel();
        File file = entry(target);
        file.delete();
        // A separate alias for each PC makes removal independent of other PCs.
        WORK.execute(() -> {
            try {
                keyStore().deleteEntry(file.getName());
            } catch (Exception ignored) {
                // No encrypted password is retained by the app after file removal.
            }
        });
    }

    private static KeyStore keyStore() throws Exception {
        KeyStore keys = KeyStore.getInstance(STORE);
        keys.load(null);
        return keys;
    }

    private static SecretKey generate(String alias) throws Exception {
        KeyGenerator generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, STORE);
        generator.init(new KeyGenParameterSpec.Builder(alias, KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                .setKeySize(256)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setRandomizedEncryptionRequired(true)
                .setUserAuthenticationRequired(true)
                .setUserAuthenticationParameters(0, KeyProperties.AUTH_BIOMETRIC_STRONG)
                .setInvalidatedByBiometricEnrollment(true)
                .build());
        return generator.generateKey();
    }

    private final class Request extends BiometricPrompt.AuthenticationCallback {
        final String target;
        final File file;
        final boolean save;
        final Callback callback;
        final CancellationSignal signal = new CancellationSignal();
        private byte[] secret;
        private volatile boolean closed;
        private Cipher cipher;
        private byte[] encrypted;

        Request(String target, byte[] password, boolean save, Callback cb) {
            this.target = target;
            file = entry(target);
            secret = password;
            this.save = save;
            callback = cb;
        }

        synchronized void clear() {
            closed = true;
            wipe(secret);
            secret = null;
        }

        synchronized byte[] take() {
            byte[] bytes = secret;
            secret = null;
            return bytes;
        }

        synchronized void hold(byte[] bytes) {
            if (closed) wipe(bytes);
            else secret = bytes;
        }

        void finish(String error) {
            if (active != this) return;
            active = null;
            boolean deliver = alive();
            byte[] result = deliver && !save && error == null ? take() : null;
            clear();
            if (deliver) callback.done(result, error);
        }

        void prepare() {
            if (closed) return;
            try {
                String alias = file.getName();
                KeyStore keys = keyStore();
                SecretKey key = (SecretKey) keys.getKey(alias, null);
                cipher = Cipher.getInstance("AES/GCM/NoPadding");
                if (save) {
                    if (key == null) key = generate(alias);
                    try {
                        cipher.init(Cipher.ENCRYPT_MODE, key);
                    } catch (KeyPermanentlyInvalidatedException invalid) {
                        cipher.init(Cipher.ENCRYPT_MODE, generate(alias));
                    }
                } else {
                    if (key == null) throw new KeyPermanentlyInvalidatedException();
                    byte[] iv = new byte[IV];
                    try (DataInputStream data = new DataInputStream(new FileInputStream(file))) {
                        if (!target.equals(data.readUTF())) throw new IOException();
                        data.readFully(iv);
                        int length = data.readInt();
                        if (length <= TAG || length > LIMIT + TAG) throw new IOException();
                        encrypted = new byte[length];
                        data.readFully(encrypted);
                        if (data.read() != -1) throw new IOException();
                    }
                    cipher.init(Cipher.DECRYPT_MODE, key, new GCMParameterSpec(TAG * 8, iv));
                }
                main.execute(this::prompt);
            } catch (KeyPermanentlyInvalidatedException invalid) {
                main.execute(() -> {
                    if (active != this) return;
                    forget(target);
                    if (alive()) callback.done(null, AGAIN);
                });
            } catch (Exception failed) {
                main.execute(() -> finish(save ? "Не удалось подготовить сохранение пароля" : AGAIN));
            }
        }

        void prompt() {
            if (active != this) return;
            if (!alive()) {
                cancel();
                return;
            }
            try {
                BiometricPrompt prompt = new BiometricPrompt.Builder(activity)
                        .setTitle(save ? "Сохранить пароль" : "Подключиться к компьютеру")
                        .setSubtitle(target)
                        .setAllowedAuthenticators(STRONG)
                        .setConfirmationRequired(true)
                        .setNegativeButton("Отмена", main, (dialog, which) -> finish(CANCELLED))
                        .build();
                prompt.authenticate(new BiometricPrompt.CryptoObject(cipher), signal, main, this);
            } catch (RuntimeException failure) {
                finish("Биометрия недоступна");
            }
        }

        @Override public void onAuthenticationError(int code, CharSequence message) {
            if (code == BiometricPrompt.BIOMETRIC_ERROR_CANCELED || code == BiometricPrompt.BIOMETRIC_ERROR_USER_CANCELED) {
                finish(CANCELLED);
            } else {
                finish("Не удалось подтвердить личность. Введите пароль вручную");
            }
        }

        @Override public void onAuthenticationSucceeded(BiometricPrompt.AuthenticationResult result) {
            if (active != this) return;
            if (result.getAuthenticationType() != BiometricPrompt.AUTHENTICATION_RESULT_TYPE_BIOMETRIC
                    || result.getCryptoObject() == null || result.getCryptoObject().getCipher() != cipher) {
                finish("Не удалось подтвердить личность");
                return;
            }
            WORK.execute(this::complete);
        }

        void complete() {
            if (closed) return;
            try {
                cipher.updateAAD(target.getBytes(StandardCharsets.UTF_8));
                if (save) {
                    byte[] input = take();
                    if (input == null) return;
                    try {
                        encrypted = cipher.doFinal(input);
                    } finally {
                        wipe(input);
                    }
                    if (!closed) persist(cipher.getIV());
                } else {
                    hold(cipher.doFinal(encrypted));
                    main.execute(() -> finish(null));
                }
            } catch (AEADBadTagException invalid) {
                main.execute(() -> finish(AGAIN));
            } catch (Exception failed) {
                main.execute(() -> finish(save ? "Не удалось сохранить пароль" : AGAIN));
            }
        }

        void persist(byte[] iv) throws IOException {
            if (iv == null || iv.length != IV || (!folder.isDirectory() && !folder.mkdirs())) throw new IOException();
            File temp = File.createTempFile("seal-", ".tmp", folder);
            try {
                try (FileOutputStream out = new FileOutputStream(temp); DataOutputStream data = new DataOutputStream(out)) {
                    data.writeUTF(target);
                    data.write(iv);
                    data.writeInt(encrypted.length);
                    data.write(encrypted);
                    out.getFD().sync();
                }
                // Publish only while this exact prompt is still current. A
                // failed or cancelled replacement leaves the old record intact.
                main.execute(() -> {
                    boolean saved = active == this && alive() && temp.renameTo(file);
                    if (!saved) temp.delete();
                    finish(saved ? null : "Не удалось сохранить пароль");
                });
            } catch (IOException | RuntimeException failed) {
                temp.delete();
                throw failed;
            }
        }
    }
}
