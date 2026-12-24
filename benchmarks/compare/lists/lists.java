// lists.java — everyday list and iteration operations over numbers, strings and records,
// and in-place edits of lists.
// Prints "RESULT=<int>". See lists.lin for the definition.
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Comparator;
import java.util.Collections;
import java.util.List;
import java.util.function.BiFunction;
import java.util.stream.Collectors;
import java.util.stream.IntStream;

public class lists {
    static final int REPS = 570;
    static final int SHORTS = 1000;
    static final int NUMBERS = 5000;
    static final int WORDS = 2000;
    static final int ROUNDS = 88;
    static final int PARTICLES = 50000;
    static final int PRODUCTS = 20000;
    static final int SHORT_RECORDS = 1000;
    static final int EDIT_REPS = 100;
    static final int EDITS = 4;
    static final int SORTED = 1000;
    static final int QUEUE = 3000;
    static final String[] SYLLABLES = {"ka", "lo", "mi", "ne", "ru", "sa", "ti", "vo"};

    // Not a record: its score field is updated in place.
    static final class Particle {
        final int id;
        final int x;
        final int y;
        final int weight;
        int score;
        final boolean alive;

        Particle(int id, int x, int y, int weight, int score, boolean alive) {
            this.id = id;
            this.x = x;
            this.y = y;
            this.weight = weight;
            this.score = score;
            this.alive = alive;
        }
    }

    record Product(int id, String name, String category, int price, int stock) {}

    interface ShortOp {
        int apply(int[] xs, int salt);
    }

    static long state = 4321;

    static int draw(int bound) {
        state = (state * 16807) % 2147483647;
        return (int) (state % bound);
    }

    static String word() {
        String a = SYLLABLES[draw(8)];
        String b = SYLLABLES[draw(8)];
        String c = SYLLABLES[draw(8)];
        return a + b + c;
    }

    static long mix(long h, int v) {
        return (h * 31 + v) % 1000000007;
    }

    static int flag(boolean b) {
        return b ? 1 : 0;
    }

    static int[] concat(int[] a, int from, int[] b, int to) {
        return IntStream.concat(Arrays.stream(a, from, a.length), Arrays.stream(b, 0, to)).toArray();
    }

    static int[] reversed(int[] xs) {
        int n = xs.length;
        int[] out = new int[n];
        for (int i = 0; i < n; i++) out[i] = xs[n - 1 - i];
        return out;
    }

    static int indexOf(int[] xs, int target) {
        for (int i = 0; i < xs.length; i++) {
            if (xs[i] == target) return i;
        }
        return -1;
    }

    // Short lists

    static int shortChain(int[] xs, int salt) {
        return Arrays.stream(xs).map(x -> x * 3 + salt).filter(x -> x % 4 != 0).sum();
    }

    static int shortSearch(int[] xs, int salt) {
        int anyLow = flag(Arrays.stream(xs).anyMatch(x -> (x + salt) % 1000 < 100));
        int allLow = flag(Arrays.stream(xs).allMatch(x -> (x + salt) % 1000 < 900));
        int first = Arrays.stream(xs).filter(x -> (x + salt) % 7 == 0).findFirst().orElse(1000);
        return anyLow + allLow * 2 + first * 4;
    }

    static int shortIndexed(int[] xs, int salt) {
        int[] kept = Arrays.stream(xs).filter(x -> (x + salt) % 2 == 0).toArray();
        return IntStream.range(0, kept.length).map(i -> kept[i] * (i + 1)).sum();
    }

    static int shortRotate(int[] xs, int salt) {
        int cut = salt % xs.length;
        int[] rotated = reversed(concat(xs, cut, xs, cut));
        int acc = 0;
        for (int i = 0; i < rotated.length; i++) acc += rotated[i] * (i + 1);
        return acc;
    }

    static int shortLookup(int[] xs, int salt) {
        int present = indexOf(xs, xs[salt % xs.length]);
        int absent = indexOf(xs, salt) >= 0 ? 100 : 0;
        return present + absent;
    }

    static int shortStats(int[] xs, int salt) {
        int[] part = Arrays.copyOfRange(xs, salt % 4, xs.length);
        return Arrays.stream(part).min().getAsInt()
            + Arrays.stream(part).max().getAsInt() * 1000
            + Arrays.stream(part).sum();
    }

    static int shortZip(int[] xs, int salt) {
        int n = xs.length;
        return IntStream.range(0, n).map(i -> (xs[i] * xs[n - 1 - i] + salt) % 1000).sum();
    }

    // Medium number lists

    static int[] refresh(int[] base, int salt) {
        return IntStream.range(0, base.length).map(i -> (base[i] * 7 + salt + i) % 10000).toArray();
    }

    static int chain(int[] xs, int salt) {
        return Arrays.stream(xs).map(x -> x + salt).filter(x -> x % 3 == 0)
            .reduce(0, (acc, x) -> (acc + x) % 1000003);
    }

    static int filterIndexed(int[] xs, int salt) {
        int[] kept = Arrays.stream(xs).filter(x -> (x + salt) % 5 < 3).toArray();
        return IntStream.range(0, kept.length).map(i -> (kept[i] + i) % 1000).sum();
    }

    static int forIndexed(int[] xs, int salt) {
        int acc = 0;
        for (int i = 0; i < xs.length; i++) acc = (acc + xs[i] * (i % 7 + 1) + salt) % 1000003;
        return acc;
    }

    static int search(int[] xs, int salt) {
        int acc = 0;
        for (int k = 0; k < 8; k++) {
            int stop = (salt * 37 + k * 631) % xs.length;
            int big = 9990 - k * 10;
            int small = 9000 + salt + k * 100;
            int value = IntStream.range(0, xs.length).filter(i -> i >= stop && xs[i] % 2 == 0)
                .map(i -> xs[i]).findFirst().orElse(0);
            int anyBig = flag(Arrays.stream(xs).anyMatch(x -> x > big));
            int allSmall = flag(Arrays.stream(xs).allMatch(x -> x < small));
            acc += value + anyBig * 3 + allSmall * 5;
        }
        int none = flag(Arrays.stream(xs).anyMatch(x -> x < 0));
        int all = flag(Arrays.stream(xs).allMatch(x -> x >= 0));
        return acc + none * 7 + all * 11;
    }

    static int stats(int[] xs) {
        return Arrays.stream(xs).sum()
            + Arrays.stream(xs).min().getAsInt() * 3
            + Arrays.stream(xs).max().getAsInt() * 5;
    }

    static int sortNumbers(int[] xs, int salt) {
        int off = salt % 100;
        int[] sorted = Arrays.stream(xs, off, off + 1000).boxed()
            .sorted(Comparator.comparingInt(x -> (x * 13 + salt) % 10007))
            .mapToInt(Integer::intValue).toArray();
        return sorted[0] + sorted[500] * 3 + sorted[999] * 7;
    }

    static int distinctNumbers(int[] xs, int salt) {
        int[] distinct = Arrays.stream(xs).map(x -> x % (500 + salt)).distinct().toArray();
        return distinct.length * 10000 + distinct[distinct.length - 1];
    }

    static int zipNumbers(int[] a, int[] b) {
        return IntStream.range(0, Math.min(a.length, b.length)).map(i -> (a[i] + b[i] * 3) % 1000).sum();
    }

    static int windows(int[] xs, int salt) {
        int length = 1000 + salt % 100;
        int sliding = IntStream.range(0, length - 7).map(i -> xs[i] + xs[i + 7] * 3).sum();
        int size = 8 + salt % 9;
        int chunked = 0;
        for (int start = 0; start < xs.length; start += size) {
            chunked += Arrays.stream(xs, start, Math.min(start + size, xs.length)).sum() % 1000;
        }
        return sliding + chunked;
    }

    static int rearrange(int[] a, int[] b, int salt) {
        int cut = salt * 4 % a.length;
        int[] joined = concat(a, cut, b, cut);
        int[] back = reversed(joined);
        int[] middle = Arrays.copyOfRange(back, 1000, 3000);
        return middle[salt] + back[0] * 3 + joined.length * 7;
    }

    static int lookup(int[] xs, int salt) {
        int acc = 0;
        for (int k = 0; k < 16; k++) {
            int target = k % 2 == 0 ? xs[(salt * 53 + k * 311) % xs.length] : 10000 + k;
            acc += indexOf(xs, target) + 1;
        }
        return acc;
    }

    // Strings

    static int joinWords(List<String> ws, int salt) {
        String line = IntStream.range(0, ws.size()).filter(i -> (i + salt) % 3 != 0)
            .mapToObj(i -> ws.get(i) + "-" + salt).collect(Collectors.joining(","));
        return line.length() * 100 + line.charAt(salt * 7 % line.length());
    }

    static int sortWords(List<String> ws, int salt) {
        List<String> sorted = ws.subList(salt, salt + 500).stream().distinct().sorted().toList();
        return sorted.size() * 1000 + sorted.get(salt % sorted.size()).charAt(0)
            + sorted.get(sorted.size() - 1).charAt(2);
    }

    static int searchWords(List<String> ws, int salt) {
        int acc = 0;
        for (int k = 0; k < 8; k++) {
            String target = ws.get((salt * 29 + k * 233) % ws.size());
            String prefix = Integer.toString(target.charAt(0) % 10);
            acc += ws.indexOf(target);
            int after = k * 200;
            String syllable = SYLLABLES[(salt + k) % 8];
            int size = IntStream.range(0, ws.size())
                .filter(i -> i > after && ws.get(i).startsWith(syllable))
                .map(i -> ws.get(i).length()).findFirst().orElse(0);
            int digits = flag(ws.stream().anyMatch(w -> w.contains(prefix)));
            int longs = flag(ws.stream().allMatch(w -> w.length() == 6));
            acc += size + digits * 3 + longs * 5;
        }
        return acc;
    }

    static int expandWords(List<String> ws, int salt) {
        List<String> expanded = IntStream.range(0, ws.size()).boxed()
            .flatMap(i -> (i + salt) % 4 == 0
                ? java.util.stream.Stream.of(ws.get(i), ws.get(i) + "s")
                : java.util.stream.Stream.of(ws.get(i)))
            .toList();
        int acc = 0;
        for (int i = 0; i < expanded.size(); i++) {
            acc = (acc + expanded.get(i).length() * (i % 5 + 1)) % 1000003;
        }
        return acc;
    }

    // Records

    static List<Particle> buildParticles(List<Particle> rows, int salt) {
        List<Particle> out = new ArrayList<>(rows.size());
        for (int i = 0; i < rows.size(); i++) {
            Particle p = rows.get(i);
            out.add(new Particle(i, (p.x + salt) % 10000, p.y, p.weight, 0, (i + salt) % 7 != 0));
        }
        return out;
    }

    static int sumX(List<Particle> rows, int salt) {
        int acc = salt;
        for (Particle p : rows) acc = (acc + p.x) % 1000003;
        return acc;
    }

    static int weighted(List<Particle> rows, int salt) {
        int acc = 0;
        for (Particle p : rows) {
            if (p.alive) acc = (acc + p.x * p.weight + p.y + salt) % 1000003;
        }
        return acc;
    }

    static int extremes(List<Particle> rows, int salt) {
        Particle low = rows.stream()
            .min(Comparator.comparingInt(p -> (p.x + salt) % 10000 * 100000 + p.id)).get();
        Particle high = rows.stream()
            .max(Comparator.comparingInt(p -> p.weight * 100000 + p.id)).get();
        return low.id + high.id * 3;
    }

    static int totalWeight(List<Particle> rows) {
        return rows.stream().mapToInt(p -> p.weight).sum() + rows.size();
    }

    static int selected(List<Particle> rows, int salt) {
        return totalWeight(rows.stream().filter(p -> p.alive && p.x > salt * 5).toList());
    }

    static int searchParticles(List<Particle> rows, int salt) {
        int acc = 0;
        for (int k = 0; k < 4; k++) {
            int wanted = (salt * 41 + k * 12503) % rows.size();
            int far = 9000 + k * 200 + salt % 100;
            int limit = 9999 - k;
            int x = rows.stream().filter(p -> p.id == wanted).mapToInt(p -> p.x).findFirst().orElse(0);
            int heavy = flag(rows.stream().anyMatch(p -> p.weight > 98 && p.x > far));
            int inRange = flag(rows.stream().allMatch(p -> p.x < limit && p.weight > 0));
            acc += x + heavy * 3 + inRange * 5;
        }
        return acc;
    }

    static int sortParticles(List<Particle> rows, int salt) {
        int off = salt * 7 % (rows.size() - 2000);
        List<Particle> sorted = new ArrayList<>(rows.subList(off, off + 2000));
        sorted.sort(Comparator.comparingInt(p -> p.x * 100000 + p.id));
        int acc = 0;
        for (int i = 0; i < 50; i++) acc = (acc + sorted.get(i).id * (i + 1)) % 1000003;
        return acc;
    }

    static int moved(List<Particle> rows, int salt) {
        List<Particle> swapped = rows.subList(0, 5000).stream()
            .map(p -> new Particle(p.id, p.y, p.x, p.weight + salt % 10, p.score, !p.alive))
            .toList();
        return weighted(swapped, salt);
    }

    static int split(List<Particle> rows, int salt) {
        List<Particle> parts = new ArrayList<>();
        for (Particle p : rows.subList(0, 5000)) {
            if (p.alive) {
                parts.add(p);
                parts.add(new Particle(p.id, p.x / 2, p.y, 1, salt, false));
            }
        }
        return sumX(parts, salt) + parts.size();
    }

    static int shortRecords(List<List<Particle>> lists, int salt) {
        int total = 0;
        for (List<Particle> rows : lists) {
            int xw = rows.stream().mapToInt(p -> p.x + p.weight).sum();
            int id = rows.stream().filter(p -> (p.x + salt) % 5 == 0).mapToInt(p -> p.id)
                .findFirst().orElse(1);
            List<Particle> kept = rows.stream().filter(p -> p.alive).toList();
            total = (total + xw + id + kept.size() * 7) % 1000003;
        }
        return total;
    }

    static void update(List<Particle> rows, int salt) {
        for (Particle p : rows) p.score = (p.score + p.x + salt) % 100000;
    }

    static int sumScore(List<Particle> rows) {
        int acc = 0;
        for (Particle p : rows) acc = (acc + p.score) % 1000003;
        return acc;
    }

    static int stockValue(List<Product> rows, int salt) {
        int acc = 0;
        for (Product p : rows) acc = (acc + p.price() * p.stock() + salt) % 1000003;
        return acc;
    }

    static int searchProducts(List<Product> rows, int salt) {
        String wanted = rows.get(salt * 17 % rows.size()).name();
        int id = rows.stream().filter(p -> p.name().equals(wanted)).mapToInt(Product::id)
            .findFirst().orElse(0);
        int cheap = flag(rows.stream().anyMatch(p -> p.price() < salt % 3));
        int named = flag(rows.stream().allMatch(p -> p.name().length() == 6));
        return id + cheap * 3 + named * 5;
    }

    static int byCategory(List<Product> rows, int salt) {
        int acc = 0;
        for (List<Product> group : rows.stream().collect(Collectors.groupingBy(Product::category)).values()) {
            acc += group.size() + stockValue(group, salt) % 10007;
        }
        return acc;
    }

    static int labels(List<Product> rows, int salt) {
        List<Product> picked = IntStream.range(0, rows.size()).filter(i -> (i + salt) % 20 == 0)
            .mapToObj(rows::get).toList();
        String text = IntStream.range(0, picked.size()).mapToObj(i -> i + ":" + picked.get(i).name())
            .collect(Collectors.joining(";"));
        return text.length() * 100 + text.charAt(salt % text.length());
    }

    // Stacks, edits by index and queues

    static int brackets(int[] xs, int salt) {
        List<Integer> open = new ArrayList<>();
        int matched = 0;
        int unmatched = 0;
        for (int x : xs) {
            int token = (x + salt) % 6;
            if (token < 3) {
                open.add(token);
            } else if (!open.isEmpty() && open.remove(open.size() - 1) == token - 3) {
                matched++;
            } else {
                unmatched++;
            }
        }
        return matched * 10000 + open.size() * 100 + unmatched;
    }

    static int undo(int[] xs, int salt) {
        List<Integer> history = new ArrayList<>();
        int total = 0;
        for (int x : xs) {
            if ((x + salt) % 4 == 0) {
                if (!history.isEmpty()) total -= history.remove(history.size() - 1);
            } else {
                history.add(x);
                total += x;
            }
        }
        int top = history.isEmpty() ? 0 : history.remove(history.size() - 1);
        return (total + top * 7 + history.size()) % 1000003;
    }

    // Removes and reinserts EDITS items by index, then drops one.
    static <T> List<T> editList(List<T> work, int salt, BiFunction<T, Integer, T> bump) {
        for (int k = 0; k < EDITS; k++) {
            T item = work.remove((salt + k * 5) % work.size());
            work.add((salt * 3 + k * 7) % work.size(), bump.apply(item, k));
        }
        work.remove(salt % work.size());
        return work;
    }

    static int editNumbers(List<Integer> xs, int salt) {
        List<Integer> work = editList(new ArrayList<>(xs), salt, (item, k) -> item + k);
        return work.get(0) + work.get(salt % work.size()) * 3 + work.get(work.size() / 2) * 7;
    }

    static int editWords(List<String> ws, int salt) {
        List<String> work = editList(new ArrayList<>(ws), salt, (item, k) -> item);
        return work.get(0).charAt(1) + work.get(salt % work.size()).charAt(3) * 128
            + work.get(work.size() / 2).charAt(5) * 16384;
    }

    static int editParticles(List<Particle> rows, int salt) {
        List<Particle> work = editList(new ArrayList<>(rows), salt, (item, k) -> item);
        int at = salt % work.size();
        return (work.get(0).id + work.get(at).x * 3 + work.get(work.size() / 2).id * 7) % 1000003;
    }

    static int sortedInsert(int[] xs, int salt) {
        List<Integer> sorted = new ArrayList<>();
        for (int i = 0; i < SORTED; i++) {
            int item = (xs[i] * 7 + salt + i) % 10000;
            int at = Collections.binarySearch(sorted, item);
            sorted.add(at < 0 ? -at - 1 : at, item);
        }
        return sorted.get(0) + sorted.get(SORTED / 2) * 3 + sorted.get(salt % SORTED) * 7
            + sorted.get(SORTED - 1) * 11;
    }

    static int drain(int[] xs, int salt) {
        List<Integer> queue = Arrays.stream(xs, salt, salt + QUEUE).boxed()
            .collect(Collectors.toCollection(ArrayList::new));
        int acc = 0;
        for (int i = 0; i < QUEUE; i++) {
            int item = queue.remove(0);
            acc = (acc + item * (i % 7 + 1)) % 1000003;
        }
        return acc;
    }

    public static void main(String[] args) {
        int[][] shorts = new int[SHORTS][];
        for (int g = 0; g < SHORTS; g++) {
            shorts[g] = new int[8 + draw(9)];
            for (int i = 0; i < shorts[g].length; i++) shorts[g][i] = draw(1000);
        }
        int[] numbers = new int[NUMBERS];
        for (int i = 0; i < NUMBERS; i++) numbers[i] = draw(10000);
        List<String> words = new ArrayList<>(WORDS);
        for (int i = 0; i < WORDS; i++) words.add(word());
        List<Particle> particles = new ArrayList<>(PARTICLES);
        for (int i = 0; i < PARTICLES; i++) {
            int x = draw(10000);
            int y = draw(10000);
            int weight = draw(100) + 1;
            boolean alive = draw(8) != 0;
            particles.add(new Particle(i, x, y, weight, 0, alive));
        }
        List<Particle> particlesByY = new ArrayList<>(particles);
        particlesByY.sort(Comparator.comparingInt(p -> p.y * 100000 + p.id));
        List<List<Particle>> shortParticles = new ArrayList<>(SHORT_RECORDS);
        for (int g = 0; g < SHORT_RECORDS; g++) {
            shortParticles.add(new ArrayList<>(particlesByY.subList(g * 37, g * 37 + 8 + g % 9)));
        }
        List<Product> products = new ArrayList<>(PRODUCTS);
        for (int i = 0; i < PRODUCTS; i++) {
            String name = word();
            String category = "c" + draw(32);
            int price = draw(10000);
            int stock = draw(100);
            products.add(new Product(i, name, category, price, stock));
        }
        List<Product> productsByPrice = new ArrayList<>(products);
        productsByPrice.sort(Comparator.comparingInt(p -> p.price() * 100000 + p.id()));

        long check = 0;
        ShortOp[] folds = {
            lists::shortChain, lists::shortSearch, lists::shortIndexed, lists::shortRotate,
            lists::shortLookup, lists::shortStats, lists::shortZip,
        };
        for (int r = 0; r < REPS; r++) {
            int salt = draw(1000);

            for (ShortOp f : folds) {
                for (int[] xs : shorts) check = mix(check, f.apply(xs, salt));
            }
            int[] heads = Arrays.stream(shorts).flatMapToInt(xs -> Arrays.stream(xs, 0, 3)).toArray();
            check = mix(check, Arrays.stream(heads).map(x -> x + salt).sum());

            int[] fresh = refresh(numbers, salt);
            check = mix(check, chain(fresh, salt));
            check = mix(check, filterIndexed(fresh, salt));
            check = mix(check, forIndexed(fresh, salt));
            check = mix(check, search(fresh, salt));
            check = mix(check, stats(fresh));
            check = mix(check, sortNumbers(fresh, salt));
            check = mix(check, distinctNumbers(fresh, salt));
            check = mix(check, zipNumbers(fresh, numbers));
            check = mix(check, windows(fresh, salt));
            check = mix(check, rearrange(fresh, numbers, salt));
            check = mix(check, lookup(fresh, salt));

            check = mix(check, joinWords(words, salt));
            check = mix(check, sortWords(words, salt));
            check = mix(check, searchWords(words, salt));
            check = mix(check, expandWords(words, salt));
        }

        for (int r = 0; r < ROUNDS; r++) {
            int salt = draw(1000);

            List<Particle> built = buildParticles(particles, salt);
            check = mix(check, sumX(built, salt));
            check = mix(check, sumX(particles, salt));
            check = mix(check, sumX(particlesByY, salt));
            check = mix(check, weighted(particles, salt));
            check = mix(check, weighted(particlesByY, salt));
            check = mix(check, extremes(particles, salt));
            check = mix(check, selected(particles, salt));
            check = mix(check, selected(particlesByY, salt));
            check = mix(check, searchParticles(particles, salt));
            check = mix(check, sortParticles(particles, salt));
            check = mix(check, moved(particles, salt));
            check = mix(check, split(particlesByY, salt));
            check = mix(check, shortRecords(shortParticles, salt));
            update(particles, salt);
            check = mix(check, sumScore(particles));

            check = mix(check, stockValue(products, salt));
            check = mix(check, stockValue(productsByPrice, salt));
            check = mix(check, searchProducts(productsByPrice, salt));
            check = mix(check, byCategory(products, salt));
            check = mix(check, labels(productsByPrice, salt));
        }

        List<List<Integer>> shortNumbers = Arrays.stream(shorts)
            .map(xs -> Arrays.stream(xs).boxed().toList())
            .toList();
        List<List<String>> shortWords = new ArrayList<>(SHORTS);
        for (int g = 0; g < SHORTS; g++) {
            shortWords.add(new ArrayList<>(words.subList(g, g + 8 + g % 9)));
        }
        for (int r = 0; r < EDIT_REPS; r++) {
            int salt = draw(1000);

            for (int[] xs : shorts) check = mix(check, brackets(xs, salt));
            check = mix(check, undo(numbers, salt));
            for (List<Integer> xs : shortNumbers) check = mix(check, editNumbers(xs, salt));
            for (List<String> ws : shortWords) check = mix(check, editWords(ws, salt));
            for (List<Particle> rows : shortParticles) check = mix(check, editParticles(rows, salt));
            check = mix(check, sortedInsert(numbers, salt));
            check = mix(check, drain(numbers, salt));
        }

        System.out.println("RESULT=" + check);
    }
}
