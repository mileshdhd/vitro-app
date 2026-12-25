package app.vitro.mobile;

import java.util.Locale;

/** Screen geometry is shared by rendering and every pointer event. */
final class Viewport {
    // Normalize only the reserved Direct code shape. The native parser
    // checks its checksum and addresses before either authentication path.
    private static final String DUAL = "(?i)VD[0123456789ABCDEFGHJKMNPQRSTVWXYZ]{40}";
    float left, top, width, height, zoom = 1;
    int screenWidth, screenHeight, frameWidth, frameHeight;

    static String target(String text) {
        String raw = text.trim();
        // Also accept U+0085 (NEXT LINE), stripped by Rust's char::is_whitespace.
        String compact = raw.replaceAll("[\\s\\p{Z}\\u0085-]", "");
        if (compact.matches("[0-9]+")) return compact;
        if (compact.matches("(?i)V6[A-Z0-9]{30}") || compact.matches(DUAL)) return compact.toUpperCase(Locale.ROOT);
        return raw;
    }

    enum Relay { NONE, ASK, INVALID_CODE }

    // Keep in sync with code::parse_target. Check saved targets again on
    // every attempt, before accessing the biometric vault or dialing.
    static Relay relayFor(String address) {
        String code = target(address);
        if (!code.matches("[1-4][0-9]{11}")) return Relay.NONE;
        // Luhn on all 12 digits, including the check digit.
        int sum = 0;
        for (int i = 0; i < code.length(); i++) {
            int n = code.charAt(i) - '0';
            if (i % 2 == 0) n *= 2;
            sum += n > 9 ? n - 9 : n;
        }
        return sum % 10 == 0 ? Relay.ASK : Relay.INVALID_CODE;
    }

    static String displayTarget(String target) {
        if (!target.matches(DUAL)) return target;
        StringBuilder label = new StringBuilder("VD");
        for (int i = 2; i < target.length(); i += 5) label.append('-').append(target, i, i + 5);
        return label.toString();
    }

    void resize(int sw, int sh, int fw, int fh) {
        if (sw == screenWidth && sh == screenHeight && fw == frameWidth && fh == frameHeight) return;
        screenWidth = sw;
        screenHeight = sh;
        frameWidth = fw;
        frameHeight = fh;
        fit();
    }

    void fit() {
        zoom = 1;
        if (frameWidth <= 0 || frameHeight <= 0) return;
        double fit = Math.min((double) screenWidth / frameWidth, (double) screenHeight / frameHeight);
        width = (float) (frameWidth * fit);
        height = (float) (frameHeight * fit);
        left = (screenWidth - width) / 2;
        top = (screenHeight - height) / 2;
    }

    void pinch(float x, float y, float factor) {
        if (!Float.isFinite(factor) || factor <= 0) return;
        float next = Math.min(8f, Math.max(1f, zoom * factor));
        float ratio = next / zoom;
        left = x - (x - left) * ratio;
        top = y - (y - top) * ratio;
        width *= ratio;
        height *= ratio;
        zoom = next;
        pan(0, 0);
    }

    void pan(float dx, float dy) {
        left = width <= screenWidth ? (screenWidth - width) / 2 : Math.max(screenWidth - width, Math.min(0, left + dx));
        top = height <= screenHeight ? (screenHeight - height) / 2 : Math.max(screenHeight - height, Math.min(0, top + dy));
    }

    boolean inside(float x, float y) {
        return width > 0 && height > 0 && x >= left && x < left + width && y >= top && y < top + height;
    }

    static int convert(float value, float origin, float extent) {
        return Math.max(0, Math.min(65535, (int) Math.round((value - origin) * 65535.0 / extent)));
    }

    int x(float value) { return convert(value, left, width); }
    int y(float value) { return convert(value, top, height); }
}
