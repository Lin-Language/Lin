// nbody.cs — floating-point numerics (Computer Language Benchmarks Game "n-body").
// Symplectic-integrator simulation of the Jovian planets + Sun over N timesteps.
// Bodies are 7 parallel double[5] arrays; every product is bound to a local BEFORE
// any add/subtract so the op sequence is bit-identical to the other languages.
// Prints "RESULT=<int>". RESULT = (long)(energy * 1e9).
using System;

static class Program
{
    const int N = 30000000;

    static void OffsetMomentum(double[] vx, double[] vy, double[] vz, double[] mass, double solarMass)
    {
        double px = 0.0, py = 0.0, pz = 0.0;
        for (int i = 0; i < 5; i++)
        {
            double mvx = vx[i] * mass[i];
            double mvy = vy[i] * mass[i];
            double mvz = vz[i] * mass[i];
            px += mvx;
            py += mvy;
            pz += mvz;
        }
        vx[0] = -px / solarMass;
        vy[0] = -py / solarMass;
        vz[0] = -pz / solarMass;
    }

    static void Advance(double[] x, double[] y, double[] z, double[] vx, double[] vy, double[] vz, double[] mass, double dt)
    {
        for (int i = 0; i < 5; i++)
        {
            for (int j = i + 1; j < 5; j++)
            {
                double dx = x[i] - x[j];
                double dy = y[i] - y[j];
                double dz = z[i] - z[j];
                double sx = dx * dx;
                double sy = dy * dy;
                double sz = dz * dz;
                double d2 = sx + sy + sz;
                double dist = Math.Sqrt(d2);
                double d2dist = d2 * dist;
                double mag = dt / d2dist;
                double mj = mass[j] * mag;
                double dxj = dx * mj;
                double dyj = dy * mj;
                double dzj = dz * mj;
                vx[i] -= dxj;
                vy[i] -= dyj;
                vz[i] -= dzj;
                double mi = mass[i] * mag;
                double dxi = dx * mi;
                double dyi = dy * mi;
                double dzi = dz * mi;
                vx[j] += dxi;
                vy[j] += dyi;
                vz[j] += dzi;
            }
        }
        for (int k = 0; k < 5; k++)
        {
            double px = dt * vx[k];
            double py = dt * vy[k];
            double pz = dt * vz[k];
            x[k] += px;
            y[k] += py;
            z[k] += pz;
        }
    }

    static double Energy(double[] x, double[] y, double[] z, double[] vx, double[] vy, double[] vz, double[] mass)
    {
        double e = 0.0;
        for (int i = 0; i < 5; i++)
        {
            double sx = vx[i] * vx[i];
            double sy = vy[i] * vy[i];
            double sz = vz[i] * vz[i];
            double v2 = sx + sy + sz;
            double half = 0.5 * mass[i];
            double ke = half * v2;
            e += ke;
            for (int j = i + 1; j < 5; j++)
            {
                double dx = x[i] - x[j];
                double dy = y[i] - y[j];
                double dz = z[i] - z[j];
                double sxx = dx * dx;
                double syy = dy * dy;
                double szz = dz * dz;
                double d2 = sxx + syy + szz;
                double dist = Math.Sqrt(d2);
                double mm = mass[i] * mass[j];
                double pe = mm / dist;
                e -= pe;
            }
        }
        return e;
    }

    static void Main()
    {
        double pi = 3.141592653589793;
        double solarMass = 4.0 * pi * pi;
        double dpy = 365.24;

        double[] x = { 0.0, 4.84143144246472090, 8.34336671824457987, 12.8943695621391310, 15.3796971148509165 };
        double[] y = { 0.0, -1.16032004402742839, 4.12479856412430479, -15.1111514016986312, -25.9193146099879641 };
        double[] z = { 0.0, -0.103622044471123109, -0.403523417114321381, -0.223307578892655734, 0.179258772950371181 };
        double[] vx = { 0.0, 0.00166007664274403694 * dpy, -0.00276742510726862411 * dpy, 0.00296460137564761618 * dpy, 0.00268067772490389322 * dpy };
        double[] vy = { 0.0, 0.00769901118419740425 * dpy, 0.00499852801234917238 * dpy, 0.00237847173959480950 * dpy, 0.00162824170038242295 * dpy };
        double[] vz = { 0.0, -0.0000690460016972063023 * dpy, 0.0000230417297573763929 * dpy, -0.0000296589568540237556 * dpy, -0.0000951592254519715870 * dpy };
        double[] mass = { solarMass, 0.000954791938424326609 * solarMass, 0.000285885980666130812 * solarMass, 0.0000436624404335156298 * solarMass, 0.000151394322145122131 * solarMass };

        OffsetMomentum(vx, vy, vz, mass, solarMass);
        for (int s = 0; s < N; s++) Advance(x, y, z, vx, vy, vz, mass, 0.01);
        double e1 = Energy(x, y, z, vx, vy, vz, mass);
        long result = (long)(e1 * 1000000000.0);
        Console.WriteLine("RESULT=" + result);
    }
}
