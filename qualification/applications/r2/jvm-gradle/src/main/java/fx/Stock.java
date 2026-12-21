package fx;

public final class Stock {
    private int units;
    public Stock(int units) { this.units = units; }
    public boolean take() { if (units <= 0) return false; units--; return true; }
    public int units() { return units; }
}
