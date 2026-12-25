package app.vitro.mobile;

import android.os.Build;
import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyProperties;
import android.util.Base64;

import java.io.IOException;
import java.math.BigInteger;
import java.nio.charset.StandardCharsets;
import java.security.GeneralSecurityException;
import java.security.InvalidKeyException;
import java.security.Key;
import java.security.KeyPairGenerator;
import java.security.KeyStore;
import java.security.MessageDigest;
import java.security.PrivateKey;
import java.security.Signature;
import java.security.SignatureException;
import java.security.cert.Certificate;
import java.security.interfaces.ECPublicKey;
import java.security.spec.ECGenParameterSpec;
import java.security.spec.ECPoint;

/**
 * Per-PC device binding, separate from Vault's mandatory biometric check
 * for each saved login. Run keystore operations on a worker thread.
 */
final class DeviceKey {
    private static final String STORE = "AndroidKeyStore";
    private static final String PREFIX = "vitro.device.p256.v1.";
    private final String alias;
    private final byte[] point;

    private DeviceKey(String alias, byte[] point) {
        this.alias = alias;
        this.point = point;
    }

    private static String alias(String target) throws GeneralSecurityException {
        // Target is already canonical. Never collapse distinct host names or ports.
        if (target == null || target.isEmpty() || target.length() > 512) throw new InvalidKeyException();
        for (int i = 0; i < target.length(); i++) {
            char c = target.charAt(i);
            if (Character.isISOControl(c) || Character.isWhitespace(c) || Character.isSurrogate(c)) {
                throw new InvalidKeyException();
            }
        }
        byte[] hash = MessageDigest.getInstance("SHA-256").digest(target.getBytes(StandardCharsets.UTF_8));
        return PREFIX + Base64.encodeToString(hash, Base64.URL_SAFE | Base64.NO_PADDING | Base64.NO_WRAP);
    }

    private static KeyStore store() throws GeneralSecurityException, IOException {
        KeyStore keys = KeyStore.getInstance(STORE);
        keys.load(null);
        return keys;
    }

    /** Only an explicit request to enroll this PC may set create=true. */
    static synchronized DeviceKey load(String target, boolean create) throws GeneralSecurityException, IOException {
        String alias = alias(target);
        KeyStore keys = store();
        if (!keys.containsAlias(alias)) {
            if (!create) return null;
            KeyGenParameterSpec.Builder spec = new KeyGenParameterSpec.Builder(alias, KeyProperties.PURPOSE_SIGN)
                    .setAlgorithmParameterSpec(new ECGenParameterSpec("secp256r1"))
                    .setDigests(KeyProperties.DIGEST_SHA256);
            // Android 12–14 have known reauthorization issues with this flag.
            if (Build.VERSION.SDK_INT >= 35) spec.setUnlockedDeviceRequired(true);
            KeyPairGenerator generator = KeyPairGenerator.getInstance(KeyProperties.KEY_ALGORITHM_EC, STORE);
            generator.initialize(spec.build());
            generator.generateKeyPair();
        }
        return new DeviceKey(alias, readPoint(keys, alias));
    }

    static synchronized void forget(String target) {
        try {
            String alias = alias(target);
            KeyStore keys = store();
            keys.deleteEntry(alias);
            if (keys.containsAlias(alias)) throw new InvalidKeyException();
        } catch (GeneralSecurityException | IOException | RuntimeException failed) {
            throw new IllegalStateException("Не удалось удалить ключ устройства", failed);
        }
    }

    private static byte[] readPoint(KeyStore keys, String alias) throws GeneralSecurityException {
        Certificate cert = keys.getCertificate(alias);
        if (cert == null || !(cert.getPublicKey() instanceof ECPublicKey)) throw new InvalidKeyException();
        ECPublicKey key = (ECPublicKey) cert.getPublicKey();
        if (key.getParams().getCurve().getField().getFieldSize() != 256) throw new InvalidKeyException();
        ECPoint xy = key.getW();
        byte[] result = new byte[65];
        result[0] = 4;
        coordinate(xy.getAffineX(), result, 1);
        coordinate(xy.getAffineY(), result, 33);
        return result;
    }

    // BigInteger's signed representation may include an extra zero sign byte.
    private static void coordinate(BigInteger value, byte[] out, int offset) throws InvalidKeyException {
        if (value == null || value.signum() < 0 || value.bitLength() > 256) throw new InvalidKeyException();
        byte[] bytes = value.toByteArray();
        int size = Math.min(bytes.length, 32);
        System.arraycopy(bytes, bytes.length - size, out, offset + 32 - size, size);
    }

    byte[] publicKey() {
        return point.clone();
    }

    String fingerprint() {
        try {
            byte[] hash = MessageDigest.getInstance("SHA-256").digest(point);
            String hex = "0123456789ABCDEF";
            StringBuilder code = new StringBuilder(10);
            for (int i = 0; i < 5; i++) {
                code.append(hex.charAt((hash[i] & 255) >>> 4)).append(hex.charAt(hash[i] & 15));
            }
            return code.insert(5, '-').toString();
        } catch (GeneralSecurityException unavailable) {
            throw new IllegalStateException(unavailable);
        }
    }

    /** JNI calls this with the authenticated protocol's 32-byte challenge.
     * SHA256withECDSA signs those bytes and returns a DER-encoded signature. */
    byte[] sign(byte[] challenge) throws GeneralSecurityException, IOException {
        if (challenge == null || challenge.length != 32) throw new SignatureException("Неверный размер запроса");
        synchronized (DeviceKey.class) {
            KeyStore keys = store();
            // A queued challenge cannot use a replacement key after forgetting.
            if (!MessageDigest.isEqual(point, readPoint(keys, alias))) throw new InvalidKeyException();
            Key handle = keys.getKey(alias, null);
            if (!(handle instanceof PrivateKey)) throw new InvalidKeyException();
            Signature signature = Signature.getInstance("SHA256withECDSA");
            signature.initSign((PrivateKey) handle);
            signature.update(challenge);
            return signature.sign();
        }
    }
}
