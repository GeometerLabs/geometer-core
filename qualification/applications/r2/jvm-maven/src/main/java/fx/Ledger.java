package fx;

public final class Ledger {
    private long balance;
    public void credit(long amount) { if (amount <= 0) throw new IllegalArgumentException("amount"); balance += amount; }
    public long balance() { return balance; }
}
