package fx;

import static org.junit.jupiter.api.Assertions.*;
import org.junit.jupiter.api.Test;

class StockTest {
    @Test void takesUntilEmpty() {
        Stock s = new Stock(1);
        assertTrue(s.take());
        assertFalse(s.take());
        assertEquals(0, s.units());
    }
}
