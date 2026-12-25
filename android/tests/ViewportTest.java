package app.vitro.mobile;

public final class ViewportTest {
    public static void main(String[] args) {
        assert Viewport.target(" 1234-5678 9012 ").equals("123456789012");
        assert Viewport.target("192.168.2.10:47047").equals("192.168.2.10:47047");
        assert Viewport.target("home-pc").equals("home-pc");
        assert Viewport.target("vd-studio").equals("vd-studio");
        String direct = "VD-04106-15QRW-K007R-RNAN1-4D000-M00C0-07004-FZZVD";
        String canonical = "VD0410615QRWK007RRNAN14D000M00C007004FZZVD";
        assert Viewport.target("  vd-04106-15qrw k007r\u00a0rnan1-4D000-M00c0-07004-fzzvd  ").equals(canonical);
        assert Viewport.target(direct).equals(canonical);
        assert Viewport.target(canonical).equals(canonical);
        assert Viewport.displayTarget(canonical).equals(direct);
        assert Viewport.displayTarget("home-pc").equals("home-pc");
        assert Viewport.target("v6-00000-00000-00000-00000-00000-00000").equals("V6000000000000000000000000000000");
        for (String address : new String[] {"1273 4567 8909", "2567-8901-2349", "3765\u00a04321\u00858766", "463728190026"}) {
            String saved = Viewport.target(address);
            assert saved.matches("[1-4][0-9]{11}");
            assert Viewport.relayFor(address) == Viewport.Relay.ASK;
            assert Viewport.relayFor(saved) == Viewport.Relay.ASK;
            assert Viewport.relayFor(saved) == Viewport.Relay.ASK; // A second session still needs consent.
            String typo = saved.substring(0, 11) + ((saved.charAt(11) - '0' + 1) % 10);
            assert Viewport.relayFor(typo) == Viewport.Relay.INVALID_CODE;
        }
        for (String address : new String[] {direct, canonical, "V6000000000000000000000000000000", "523000000001",
                "2118 2863 5203 2932", "123456789", "192.168.2.10:47047", "[::1]:47047", "home-pc"}) {
            assert Viewport.relayFor(address) == Viewport.Relay.NONE;
        }
        Viewport v = new Viewport();
        v.resize(1000,2000,1920,1080);
        assert !v.inside(500,100);
        assert v.inside(500,1000);
        assert v.x(500)==32768 && v.y(1000)==32768;
        assert v.x(-1000)==0 && v.y(3000)==65535;
        int x = v.x(260), y = v.y(920);
        v.pinch(260,920,2);
        assert v.x(260)==x && v.y(1000)==32768 && v.y(920)>y;
        y=v.y(920);
        v.pinch(260,920,2);
        assert v.x(260)==x && Math.abs(v.y(920)-y)<=1;
        v.pan(-10000,0);
        assert v.x(1000)==65535;
        v.pan(10000,0);
        assert v.x(0)==0;
        v.pinch(500,1000,100);
        assert v.zoom==8;
        v.resize(1920,1080,1920,1080);
        assert v.zoom==1 && v.left==0 && v.top==0;
        byte[] original = "пароль🔐".getBytes(java.nio.charset.StandardCharsets.UTF_8);
        SavedLogin old = SavedLogin.open(original.clone());
        assert old.publicKey == null && java.util.Arrays.equals(original, old.password);
        byte[] key = new byte[65];
        key[0] = 4;
        key[64] = 67;
        byte[] record = SavedLogin.pair(original, key);
        byte[] damaged = record.clone();
        damaged[3] = 2;
        SavedLogin paired = SavedLogin.open(record);
        assert java.util.Arrays.equals(key, paired.publicKey);
        assert java.util.Arrays.equals(original, paired.password);
        assert java.util.Arrays.equals(record, new byte[record.length]);
        for (byte[] bad : new byte[][] { damaged, {(byte)0xff}, new byte[0] }) {
            try {
                SavedLogin.open(bad);
                throw new AssertionError("Invalid binding accepted");
            } catch (IllegalArgumentException expected) {
                assert java.util.Arrays.equals(bad, new byte[bad.length]);
            }
        }
        System.out.println("Android viewport, address, relay consent routing, saved login and migration tests passed");
    }
}
