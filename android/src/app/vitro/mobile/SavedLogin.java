package app.vitro.mobile;

import java.util.Arrays;

/** Only used inside the biometric vault. The 0.9.0 payload is a UTF-8
 * password. A leading 0xff can never occur there. Never downgrade an
 * unknown or damaged paired entry to an ordinary password login. */
final class SavedLogin {
    private static final byte[] PREFIX = {(byte)0xff, 'V', 'T', 1};
    private static final int END = PREFIX.length + 65;
    final byte[] password;
    final byte[] publicKey;

    private SavedLogin(byte[] password, byte[] publicKey) {
        this.password = password;
        this.publicKey = publicKey;
    }

    static SavedLogin open(byte[] record) {
        if (record == null || record.length == 0) throw new IllegalArgumentException();
        if (record[0] != PREFIX[0]) return new SavedLogin(record, null);
        try {
            if (record.length <= END || !Arrays.equals(PREFIX, Arrays.copyOf(record, PREFIX.length))
                    || record[PREFIX.length] != 4) throw new IllegalArgumentException();
            return new SavedLogin(Arrays.copyOfRange(record, END, record.length),
                    Arrays.copyOfRange(record, PREFIX.length, END));
        } finally {
            Arrays.fill(record, (byte)0);
        }
    }

    static byte[] pair(byte[] password, byte[] publicKey) {
        if (password.length == 0 || publicKey.length != 65 || publicKey[0] != 4) {
            throw new IllegalArgumentException();
        }
        byte[] record = Arrays.copyOf(PREFIX, END + password.length);
        System.arraycopy(publicKey, 0, record, PREFIX.length, publicKey.length);
        System.arraycopy(password, 0, record, END, password.length);
        return record;
    }
}
