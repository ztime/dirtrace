public class Sample {
    public static String classify(int x, int[] items) {
        if (x > 0 && x < 10) return "small";
        else if (x >= 10) return "big";
        for (int i : items) { while (i > 0) { i--; } }
        switch (x) {
            case -1: return "m";
            case -2: return "n";
            default: return x < 0 ? "neg" : "zero";
        }
    }
    static int a() { return b(); }
    static int b() { return c(); }
    static int c() { return 1; }
    public static int d() { return a(); }
    public int save(int x) { return check(x); }
    private int check(int x) { return x; }
}
