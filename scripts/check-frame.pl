#!/usr/bin/env perl
# Checks the blue frame that difftexr draws around a changed image.
#
# With two binary PPM files, renderings of the same page without and with
# markup, it succeeds if the frame runs along every edge of the image (which
# is grey), reaches no further, and the image is where it is without markup,
# so the frame took no space.
#
# With --count-blue and one PPM file, it prints the number of blue pixels.
use strict;
use warnings;

# Returns the width, height and pixel bytes of a binary PPM file.
sub read_ppm {
    my ($path) = @_;
    open my $fh, '<:raw', $path or die "cannot read $path: $!\n";
    local $/;
    my $data = <$fh>;
    my @fields;
    while (@fields < 4) {
        $data =~ s/\A\s*(?:#[^\n]*\n\s*)*(\S+)// or die "$path is not a PPM file\n";
        push @fields, $1;
    }
    $data =~ s/\A\s//;
    my ($magic, $width, $height, $max) = @fields;
    die "$path is not a binary PPM file with 8-bit channels\n"
        unless $magic eq 'P6' && $max == 255;
    return ($width, $height, $data);
}

# Calls the function for each pixel, with its x, y, red, green and blue.
sub each_pixel {
    my ($width, $height, $data, $function) = @_;
    for my $y (0 .. $height - 1) {
        for my $x (0 .. $width - 1) {
            $function->($x, $y, unpack 'C3', substr($data, 3 * ($y * $width + $x), 3));
        }
    }
}

sub is_grey { my ($r, $g, $b) = @_; abs($r - 128) <= 3 && abs($g - 128) <= 3 && abs($b - 128) <= 3 }
sub is_blue { my ($r, $g, $b) = @_; $b > 150 && $r < 110 && $g < 110 }

if (@ARGV == 2 && $ARGV[0] eq '--count-blue') {
    my $count = 0;
    each_pixel(read_ppm($ARGV[1]), sub { $count++ if is_blue(@_[2 .. 4]) });
    print "$count\n";
    exit 0;
}
die "usage: $0 BARE.ppm FRAMED.ppm | --count-blue FILE.ppm\n" unless @ARGV == 2;
my ($bare_path, $framed_path) = @ARGV;

# The image is the rows and columns with at least 20 pixels of its grey.
# Text has grey pixels too, at its smoothed edges, but never that many in
# one row or column.
my (%rows, %columns);
each_pixel(read_ppm($bare_path), sub {
    my ($x, $y) = @_;
    return unless is_grey(@_[2 .. 4]);
    $rows{$y}++;
    $columns{$x}++;
});
my @ys = sort { $a <=> $b } grep { $rows{$_} >= 20 } keys %rows;
my @xs = sort { $a <=> $b } grep { $columns{$_} >= 20 } keys %columns;
die "no image found in $bare_path\n" unless @xs && @ys;
my ($left, $top, $right, $bottom) = ($xs[0], $ys[0], $xs[-1], $ys[-1]);

# Blue pixels within 2 pixels of each edge, and any further out.
my %edge = (left => 0, right => 0, top => 0, bottom => 0);
my ($outside, $grey_outside) = (0, 0);
my $near = sub { abs($_[0] - $_[1]) <= 2 };
each_pixel(read_ppm($framed_path), sub {
    my ($x, $y, @rgb) = @_;
    my $inside = $x >= $left - 2 && $x <= $right + 2 && $y >= $top - 2 && $y <= $bottom + 2;
    if (is_blue(@rgb)) {
        if (!$inside) {
            $outside++;
            return;
        }
        $edge{left}++ if $near->($x, $left);
        $edge{right}++ if $near->($x, $right);
        $edge{top}++ if $near->($y, $top);
        $edge{bottom}++ if $near->($y, $bottom);
    } elsif (is_grey(@rgb) && !$inside) {
        $grey_outside++;
    }
});

my @problems;
my %length = (left => $bottom - $top, right => $bottom - $top,
    top => $right - $left, bottom => $right - $left);
for my $side (sort keys %edge) {
    push @problems, "the $side edge has $edge{$side} blue pixels for a length of $length{$side}"
        if $edge{$side} < 0.9 * $length{$side};
}
push @problems, "$outside blue pixels lie outside the image" if $outside;
push @problems, "the image moved" if $grey_outside > 20;
if (@problems) {
    print "image $left $top $right $bottom: ", join('; ', @problems), "\n";
    exit 1;
}
