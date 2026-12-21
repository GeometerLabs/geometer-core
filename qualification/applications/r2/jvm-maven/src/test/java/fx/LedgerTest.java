package fx;

import static org.junit.jupiter.api.Assertions.*;
import org.junit.jupiter.api.Test;

class LedgerTest {
    @Test void credits() { Ledger l = new Ledger(); l.credit(5); assertEquals(5, l.balance()); }
    @Test void rejectsNonPositive() { assertThrows(IllegalArgumentException.class, () -> new Ledger().credit(0)); }
}
