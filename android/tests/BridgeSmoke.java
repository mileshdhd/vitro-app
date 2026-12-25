package app.vitro.mobile;

import java.nio.charset.StandardCharsets;
import java.security.KeyPair;
import java.security.KeyPairGenerator;
import java.security.Signature;
import java.security.interfaces.ECPublicKey;
import java.security.spec.ECGenParameterSpec;
import java.util.Arrays;

/** Runs the same Java JNI declarations on a desktop JVM against a local fixture. */
public final class BridgeSmoke {
    public static void main(String[] args) throws Exception {
        if (args.length != 1 || !args[0].matches("127\\.0\\.0\\.1:[0-9]+")) throw new IllegalArgumentException();
        byte[] password = "test-password Я".getBytes(StandardCharsets.UTF_8);
        try {
            int status = Bridge.connect(args[0], password);
            if (status != 0) throw new AssertionError(status);
            assert Arrays.equals(password, new byte[password.length]);
            int[] frame = next();
            assert frame.length == 2 + 64 * 64 && frame[0] == 64 && frame[1] == 64;
            assert frame[2] == 0xffdb1b04;
            Bridge.event(0, 45000, 60000);
            Bridge.event(1, 0, 1);
            Bridge.event(1, 0, 0);
            Bridge.key(13);
            Bridge.send(4, 0, 0, "Привет 😀");
            assert next()[0] == -10;
        } finally {
            Bridge.close();
        }
        testDevice(args[0]);
        System.out.println("JNI desktop and trusted device smoke tests passed");
    }

    // Ephemeral software key for the desktop JVM test only.
    private static final class TestKey {
        final Thread owner = Thread.currentThread();
        final KeyPair pair;
        volatile int signatures;
        volatile boolean fail;

        TestKey() throws Exception {
            KeyPairGenerator generator = KeyPairGenerator.getInstance("EC");
            generator.initialize(new ECGenParameterSpec("secp256r1"));
            pair = generator.generateKeyPair();
        }

        public byte[] publicKey() {
            assert Thread.currentThread() != owner;
            ECPublicKey key = (ECPublicKey) pair.getPublic();
            byte[] point = new byte[65];
            point[0] = 4;
            coordinate(point, 1, key.getW().getAffineX().toByteArray());
            coordinate(point, 33, key.getW().getAffineY().toByteArray());
            return point;
        }

        private static void coordinate(byte[] point, int offset, byte[] n) {
            int length = Math.min(32, n.length);
            System.arraycopy(n, n.length - length, point, offset + 32 - length, length);
        }

        public byte[] sign(byte[] challenge) throws Exception {
            assert Thread.currentThread() != owner && challenge.length == 32;
            signatures++;
            if (fail) throw new IllegalStateException("simulated unavailable key");
            Signature signer = Signature.getInstance("SHA256withECDSA");
            signer.initSign(pair.getPrivate());
            signer.update(challenge);
            return signer.sign();
        }
    }

    private static void attempt(String target, Object key, boolean enroll, int expected) throws Exception {
        byte[] pass = "test-password Я".getBytes(StandardCharsets.UTF_8);
        try {
            int status = Bridge.connectDevice(target, pass, key, enroll);
            if (status != expected) throw new AssertionError("Expected " + expected + ", got " + status);
            assert Arrays.equals(pass, new byte[pass.length]);
            if (status == 0) {
                int[] frame = next();
                assert frame.length == 2 + 64 * 64 && frame[2] == 0xffdb1b04;
            }
        } finally {
            Bridge.close();
        }
    }

    private static void testDevice(String target) throws Exception {
        attempt(target, null, true, -14);
        attempt(target, new Object(), true, -14);
        attempt(target, new Object() { public byte[] publicKey() { return new byte[65]; } }, true, -14);
        TestKey key = new TestKey();
        attempt(target, key, true, 0);
        attempt(target, key, false, 0);
        assert key.signatures == 2;
        attempt(target, new TestKey(), false, -13);
        key.fail = true;
        attempt(target, key, false, -14);
        assert key.signatures == 3;
    }

    private static int[] next() throws Exception {
        long deadline = System.nanoTime() + 15000000000L;
        while (System.nanoTime() < deadline) {
            int[] frame = Bridge.poll();
            if (frame != null) return frame;
            Thread.sleep(5);
        }
        throw new AssertionError("Timed out waiting for a frame");
    }
}
